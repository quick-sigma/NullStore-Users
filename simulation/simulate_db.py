#!/usr/bin/env python3
"""Simulación de la base NullStore para validar los supuestos del modelo.

Aplica el esquema de autenticación (migrations/001_auth.sql) y el esquema de
comercio (simulation/schema/002_cart_order.sql) en un SQLite temporal, siembra
datos y ejecuta escenarios de:

- constraints de identidad, sesiones, TOTP y recuperación;
- carrito público en IndexedDB (simulado en memoria);
- carrito privado server-side;
- fusión de carrito con suma por SKU y tope de stock;
- checkout invitado con contact_email;
- borrado de usuario y preservación de órdenes;
- auditoría y cascadas.

No toca rqlite. Solo crea una base temporal e imprime PASS/FAIL.
"""

from __future__ import annotations

import hashlib
import sqlite3
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
AUTH_SQL = ROOT / "migrations" / "001_auth.sql"
COMMERCE_SQL = ROOT / "simulation" / "schema" / "002_cart_order.sql"
NOW = "2026-12-07T00:00:00Z"
LATER = "2026-12-08T00:00:00Z"


class Report:
    def __init__(self) -> None:
        self.results: list[tuple[str, bool, str]] = []

    def record(self, label: str, ok: bool, detail: str = "") -> None:
        self.results.append((label, ok, detail))

    def check(self, label: str, condition: bool, detail: str = "") -> None:
        self.record(label, bool(condition), detail)

    def equal(self, label: str, actual, expected) -> None:
        self.check(label, actual == expected, f"actual={actual!r} esperado={expected!r}")

    def fail(self, label: str, detail: str = "") -> None:
        self.record(label, False, detail)

    def summary(self) -> int:
        passed = sum(1 for _, ok, _ in self.results if ok)
        failed = len(self.results) - passed
        print(f"\nRESULTADO: {passed} PASS / {failed} FAIL")
        for label, ok, detail in self.results:
            if not ok:
                print(f"FAIL: {label} {detail}")
        return 0 if failed == 0 else 1


class GuestCart:
    """Simulación del carrito público en IndexedDB."""

    MAX_ITEMS = 10

    def __init__(self) -> None:
        self.items: dict[str, int] = {}

    def add(self, sku: str, qty: int = 1) -> None:
        if qty <= 0:
            raise ValueError("qty debe ser > 0")
        if sku not in self.items and len(self.items) >= self.MAX_ITEMS:
            raise ValueError("guest_cart_limit")
        self.items[sku] = self.items.get(sku, 0) + qty

    def remove(self, sku: str) -> None:
        self.items.pop(sku, None)

    def clear(self) -> None:
        self.items.clear()

    def __len__(self) -> int:
        return len(self.items)


class Simulation:
    def __init__(self, db_path: Path, report: Report) -> None:
        self.db_path = db_path
        self.report = report
        self.conn = sqlite3.connect(db_path)
        self.conn.isolation_level = None
        self.conn.execute("PRAGMA foreign_keys = ON")

    def apply_schema(self) -> None:
        self.conn.executescript(AUTH_SQL.read_text(encoding="utf-8"))
        self.conn.executescript(COMMERCE_SQL.read_text(encoding="utf-8"))

    # ------------------------------------------------------------------
    # Helpers de datos
    # ------------------------------------------------------------------

    def add_user(
        self,
        public_id: str,
        email: str,
        *,
        kind: str = "customer",
        status: str = "active",
        password_hash: str | None = "argon2id-hash",
        verified: bool = True,
    ) -> int:
        self.conn.execute(
            """
            INSERT INTO app_user(
                public_id, email, email_verified_at, password_hash,
                display_name, kind, status, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                public_id,
                email,
                NOW if verified else None,
                password_hash,
                public_id,
                kind,
                status,
                NOW,
                NOW,
            ),
        )
        row = self.conn.execute(
            "SELECT id FROM app_user WHERE public_id = ?", (public_id,)
        ).fetchone()
        assert row is not None
        return int(row[0])

    def assign_role(self, user_id: int, role_name: str) -> None:
        self.conn.execute(
            "INSERT INTO user_role(user_id, role_id) "
            "SELECT ?, id FROM role WHERE name = ?",
            (user_id, role_name),
        )

    def add_session(
        self,
        user_id: int,
        *,
        token: bytes,
        kind: str = "customer",
        mfa_at: str | None = None,
    ) -> None:
        self.conn.execute(
            """
            INSERT INTO user_session(
                user_id, token_hash, kind, created_at, last_seen_at,
                idle_expires_at, expires_at, mfa_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                user_id,
                hashlib.sha256(token).digest(),
                kind,
                NOW,
                NOW,
                LATER,
                LATER,
                mfa_at,
            ),
        )

    def ensure_cart(self, user_id: int) -> int:
        row = self.conn.execute(
            "SELECT id FROM user_cart WHERE user_id = ?", (user_id,)
        ).fetchone()
        if row:
            return int(row[0])
        self.conn.execute(
            "INSERT INTO user_cart(user_id, created_at, updated_at) VALUES (?, ?, ?)",
            (user_id, NOW, NOW),
        )
        row = self.conn.execute(
            "SELECT id FROM user_cart WHERE user_id = ?", (user_id,)
        ).fetchone()
        assert row is not None
        return int(row[0])

    def cart_qty(self, cart_id: int, product_id: int, variant_id: int | None) -> int:
        row = self.conn.execute(
            """
            SELECT qty FROM user_cart_item
            WHERE cart_id = ? AND product_id = ? AND IFNULL(variant_id, 0) = IFNULL(?, 0)
            """,
            (cart_id, product_id, variant_id),
        ).fetchone()
        return int(row[0]) if row else 0

    def set_cart_qty(
        self, cart_id: int, product_id: int, variant_id: int | None, qty: int
    ) -> None:
        row = self.conn.execute(
            """
            SELECT id FROM user_cart_item
            WHERE cart_id = ? AND product_id = ? AND IFNULL(variant_id, 0) = IFNULL(?, 0)
            """,
            (cart_id, product_id, variant_id),
        ).fetchone()
        if row:
            self.conn.execute(
                "UPDATE user_cart_item SET qty = ?, updated_at = ? WHERE id = ?",
                (qty, NOW, int(row[0])),
            )
        else:
            self.conn.execute(
                """
                INSERT INTO user_cart_item(
                    cart_id, product_id, variant_id, qty, position, added_at, updated_at
                ) VALUES (?, ?, ?, ?, 0, ?, ?)
                """,
                (cart_id, product_id, variant_id, qty, NOW, NOW),
            )

    def add_order(
        self,
        public_id: str,
        *,
        user_id: int | None,
        contact_email: str | None,
        status: str = "pending",
        tracking: bytes | None = None,
    ) -> int:
        self.conn.execute(
            """
            INSERT INTO shop_order(
                public_id, user_id, contact_email, status, currency,
                subtotal_clp, shipping_clp, total_clp, tracking_token_hash,
                created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'CLP', 0, 0, 0, ?, ?, ?)
            """,
            (
                public_id,
                user_id,
                contact_email,
                status,
                hashlib.sha256(tracking).digest() if tracking else None,
                NOW,
                NOW,
            ),
        )
        row = self.conn.execute(
            "SELECT id FROM shop_order WHERE public_id = ?", (public_id,)
        ).fetchone()
        assert row is not None
        return int(row[0])

    def add_order_item(
        self,
        order_id: int,
        *,
        product_id: int,
        sku: str,
        name: str,
        unit_price_clp: int,
        qty: int,
        variant_id: int | None = None,
        line_total_clp: int | None = None,
    ) -> None:
        if line_total_clp is None:
            line_total_clp = unit_price_clp * qty
        self.conn.execute(
            """
            INSERT INTO shop_order_item(
                order_id, product_id, variant_id, sku, name,
                unit_price_clp, qty, line_total_clp, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (order_id, product_id, variant_id, sku, name, unit_price_clp, qty, line_total_clp, NOW),
        )

    # ------------------------------------------------------------------
    # Escenarios
    # ------------------------------------------------------------------

    def test_schema(self) -> None:
        tables = {
            row[0]
            for row in self.conn.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table'"
            )
        }
        expected = {
            "app_user", "role", "permission", "role_permission", "user_role",
            "user_session", "email_token", "mfa_totp", "mfa_recovery_code",
            "webauthn_credential", "recovery_key", "recovery_request",
            "login_attempt", "audit_log", "schema_migration",
            "user_cart", "user_cart_item", "shop_order", "shop_order_item",
            "shop_order_status_history",
        }
        self.report.equal("tablas esperadas creadas", expected - tables, set())
        migrations = {
            row[0]
            for row in self.conn.execute("SELECT version FROM schema_migration")
        }
        self.report.equal("migraciones 1 y 2 aplicadas", migrations, {1, 2})
        roles = self.conn.execute("SELECT COUNT(*) FROM role").fetchone()[0]
        perms = self.conn.execute("SELECT COUNT(*) FROM permission").fetchone()[0]
        self.report.equal("roles sembrados", roles, 5)
        self.report.equal("permisos sembrados", perms, 8)

    def test_identity_constraints(self) -> None:
        owner = self.add_user("owner", "owner@example.com", kind="staff")
        self.assign_role(owner, "owner")
        self.add_user("admin", "admin@example.com", kind="staff")
        self.add_user("customer", "customer@example.com")

        try:
            self.add_user("dup-email", "OWNER@example.com")
        except sqlite3.IntegrityError:
            self.report.check("email único sin distinguir mayúsculas", True)
        else:
            self.report.fail("email único sin distinguir mayúsculas")

        try:
            self.add_user("bad-kind", "bad-kind@example.com", kind="root")
        except sqlite3.IntegrityError:
            self.report.check("kind inválido rechazado", True)
        else:
            self.report.fail("kind inválido rechazado")

        try:
            self.add_user("bad-status", "bad-status@example.com", status="deleted")
        except sqlite3.IntegrityError:
            self.report.check("status inválido rechazado", True)
        else:
            self.report.fail("status inválido rechazado")

        try:
            self.add_user("dup-public", "another@example.com")
            self.conn.execute(
                "UPDATE app_user SET public_id = 'owner' WHERE public_id = 'dup-public'"
            )
        except sqlite3.IntegrityError:
            self.report.check("public_id único", True)
        else:
            self.report.fail("public_id único")

        self.report.equal(
            "owner tiene rol owner",
            self.conn.execute(
                """
                SELECT COUNT(*) FROM user_role ur
                JOIN role r ON r.id = ur.role_id
                WHERE ur.user_id = ? AND r.name = 'owner'
                """,
                (owner,),
            ).fetchone()[0],
            1,
        )

    def test_sessions_mfa(self) -> None:
        user = self.add_user("sessions", "sessions@example.com")
        self.add_session(user, token=b"session-token-1")
        try:
            self.add_session(user, token=b"session-token-1")
        except sqlite3.IntegrityError:
            self.report.check("token de sesión único", True)
        else:
            self.report.fail("token de sesión único")

        try:
            self.add_session(user, token=b"admin-token", kind="admin")
            self.report.check("sesión admin creada", True)
        except sqlite3.IntegrityError as exc:
            self.report.fail("sesión admin creada", repr(exc))

        try:
            self.add_session(user, token=b"bad-kind-token", kind="root")
        except sqlite3.IntegrityError:
            self.report.check("tipo de sesión inválido rechazado", True)
        else:
            self.report.fail("tipo de sesión inválido rechazado")

        self.conn.execute(
            "INSERT INTO mfa_totp(user_id, secret_encrypted, created_at) VALUES (?, ?, ?)",
            (user, b"encrypted-secret", NOW),
        )
        try:
            self.conn.execute(
                "INSERT INTO mfa_totp(user_id, secret_encrypted, created_at) VALUES (?, ?, ?)",
                (user, b"other", NOW),
            )
        except sqlite3.IntegrityError:
            self.report.check("un TOTP por usuario", True)
        else:
            self.report.fail("un TOTP por usuario")

        self.conn.execute(
            "INSERT INTO mfa_recovery_code(user_id, code_hash, created_at) VALUES (?, ?, ?)",
            (user, b"recovery-code-1", NOW),
        )
        self.report.equal(
            "código de recuperación creado",
            self.conn.execute(
                "SELECT COUNT(*) FROM mfa_recovery_code WHERE user_id = ?", (user,)
            ).fetchone()[0],
            1,
        )

        self.conn.execute(
            "INSERT INTO email_token(user_id, kind, token_hash, expires_at, created_at) "
            "VALUES (?, 'verify', ?, ?, ?)",
            (user, b"email-token-1", LATER, NOW),
        )
        try:
            self.conn.execute(
                "INSERT INTO email_token(user_id, kind, token_hash, expires_at, created_at) "
                "VALUES (?, 'verify', ?, ?, ?)",
                (user, b"email-token-1", LATER, NOW),
            )
        except sqlite3.IntegrityError:
            self.report.check("token de email único", True)
        else:
            self.report.fail("token de email único")

        try:
            self.conn.execute(
                "INSERT INTO email_token(user_id, kind, token_hash, expires_at, created_at) "
                "VALUES (?, 'bad', ?, ?, ?)",
                (user, b"email-token-bad", LATER, NOW),
            )
        except sqlite3.IntegrityError:
            self.report.check("tipo de token de email inválido rechazado", True)
        else:
            self.report.fail("tipo de token de email inválido rechazado")

        self.conn.execute(
            "INSERT INTO webauthn_credential(user_id, credential_id, public_key, created_at) "
            "VALUES (?, ?, ?, ?)",
            (user, b"credential-1", b"public-key", NOW),
        )
        try:
            self.conn.execute(
                "INSERT INTO webauthn_credential(user_id, credential_id, public_key, created_at) "
                "VALUES (?, ?, ?, ?)",
                (user, b"credential-1", b"other-key", NOW),
            )
        except sqlite3.IntegrityError:
            self.report.check("credential_id de passkey único", True)
        else:
            self.report.fail("credential_id de passkey único")

    def test_recovery(self) -> None:
        owner = self.add_user("recovery-owner", "recovery-owner@example.com", kind="staff")
        approver = self.add_user("recovery-approver", "recovery-approver@example.com", kind="staff")
        creator = self.add_user("recovery-creator", "recovery-creator@example.com", kind="staff")

        self.conn.execute(
            "INSERT INTO recovery_key(user_id, key_hash, key_prefix, created_by, created_at, expires_at) "
            "VALUES (?, ?, 'NSR-1234', ?, ?, ?)",
            (owner, hashlib.sha256(b"master-key").digest(), creator, NOW, LATER),
        )
        try:
            self.conn.execute(
                "INSERT INTO recovery_key(user_id, key_hash, key_prefix, created_by, created_at, expires_at) "
                "VALUES (?, ?, 'NSR-9999', ?, ?, ?)",
                (owner, hashlib.sha256(b"master-key").digest(), creator, NOW, LATER),
            )
        except sqlite3.IntegrityError:
            self.report.check("hash de llave maestra único", True)
        else:
            self.report.fail("hash de llave maestra único")

        key_id = self.conn.execute(
            "SELECT id FROM recovery_key WHERE user_id = ?", (owner,)
        ).fetchone()[0]
        self.conn.execute(
            """
            INSERT INTO recovery_request(
                user_id, recovery_key_id, status, requested_at, execute_after,
                approved_by, approved_at
            ) VALUES (?, ?, 'approved', ?, ?, ?, ?)
            """,
            (owner, key_id, NOW, LATER, approver, NOW),
        )
        try:
            self.conn.execute(
                """
                INSERT INTO recovery_request(
                    user_id, recovery_key_id, status, requested_at, execute_after
                ) VALUES (?, ?, 'unknown', ?, ?)
                """,
                (owner, key_id, NOW, LATER),
            )
        except sqlite3.IntegrityError:
            self.report.check("estado de recuperación inválido rechazado", True)
        else:
            self.report.fail("estado de recuperación inválido rechazado")

        self.conn.execute("DELETE FROM app_user WHERE id = ?", (approver,))
        row = self.conn.execute(
            "SELECT approved_by FROM recovery_request WHERE user_id = ?", (owner,)
        ).fetchone()
        self.report.equal("approved_by se anula al borrar aprobador", row[0], None)

        self.conn.execute("DELETE FROM app_user WHERE id = ?", (creator,))
        row = self.conn.execute(
            "SELECT created_by FROM recovery_key WHERE user_id = ?", (owner,)
        ).fetchone()
        self.report.equal("created_by se anula al borrar creador", row[0], None)

    def test_guest_cart_limit(self) -> None:
        cart = GuestCart()
        for i in range(10):
            cart.add(f"SKU-{i + 1}")
        self.report.equal("carrito público acepta 10 SKUs", len(cart), 10)
        try:
            cart.add("SKU-11")
        except ValueError:
            self.report.check("carrito público rechaza el SKU 11", True)
        else:
            self.report.fail("carrito público rechaza el SKU 11")
        cart.remove("SKU-1")
        try:
            cart.add("SKU-11")
            self.report.check("carrito público permite reemplazar tras quitar uno", True)
        except ValueError:
            self.report.fail("carrito público permite reemplazar tras quitar uno")
        self.report.equal("carrito público se queda en 10", len(cart), 10)

        # El carrito público no crea filas en la base.
        rows = self.conn.execute("SELECT COUNT(*) FROM user_cart").fetchone()[0]
        self.report.equal("carrito público no ocupa filas en user_cart", rows, 0)

    def test_private_cart(self) -> None:
        user = self.add_user("private-cart", "private-cart@example.com")
        cart_id = self.ensure_cart(user)
        self.report.check("carrito privado creado", cart_id > 0)
        try:
            self.ensure_cart(user)
            self.report.check("un carrito por usuario", True)
        except sqlite3.IntegrityError:
            self.report.fail("un carrito por usuario")

        for i in range(12):
            self.set_cart_qty(cart_id, 100 + i, None, 1)
        count = self.conn.execute(
            "SELECT COUNT(*) FROM user_cart_item WHERE cart_id = ?", (cart_id,)
        ).fetchone()[0]
        self.report.equal("carrito privado no aplica el límite de 10", count, 12)

        self.set_cart_qty(cart_id, 100, None, 3)
        self.report.equal("actualizar cantidad no duplica fila", self.cart_qty(cart_id, 100, None), 3)

        try:
            self.conn.execute(
                "INSERT INTO user_cart_item(cart_id, product_id, variant_id, qty, added_at, updated_at) "
                "VALUES (?, 100, NULL, 1, ?, ?)",
                (cart_id, NOW, NOW),
            )
        except sqlite3.IntegrityError:
            self.report.check("ítem duplicado rechazado", True)
        else:
            self.report.fail("ítem duplicado rechazado")

        try:
            self.conn.execute(
                "INSERT INTO user_cart_item(cart_id, product_id, variant_id, qty, added_at, updated_at) "
                "VALUES (?, 999, NULL, 0, ?, ?)",
                (cart_id, NOW, NOW),
            )
        except sqlite3.IntegrityError:
            self.report.check("cantidad cero rechazada", True)
        else:
            self.report.fail("cantidad cero rechazada")

        self.conn.execute("DELETE FROM app_user WHERE id = ?", (user,))
        rows = self.conn.execute(
            "SELECT COUNT(*) FROM user_cart_item WHERE cart_id = ?", (cart_id,)
        ).fetchone()[0]
        self.report.equal("borrar usuario borra su carrito e ítems", rows, 0)

    def merge_cart(
        self,
        user_id: int,
        guest: GuestCart,
        catalog: dict[str, tuple[int, int | None, int]],
    ) -> None:
        cart_id = self.ensure_cart(user_id)
        for sku, qty in guest.items.items():
            product_id, variant_id, stock = catalog[sku]
            current = self.cart_qty(cart_id, product_id, variant_id)
            self.set_cart_qty(cart_id, product_id, variant_id, min(current + qty, stock))
        guest.clear()

    def test_merge(self) -> None:
        user = self.add_user("merge-user", "merge@example.com")
        catalog = {
            "SKU-1": (1, None, 4),
            "SKU-2": (2, None, 10),
            "SKU-3": (3, None, 3),
            "SKU-4": (4, 7, 5),
        }
        cart_id = self.ensure_cart(user)
        self.set_cart_qty(cart_id, 1, None, 3)
        self.set_cart_qty(cart_id, 2, None, 9)
        self.set_cart_qty(cart_id, 4, 7, 1)

        guest = GuestCart()
        guest.add("SKU-1", 2)
        guest.add("SKU-2", 1)
        guest.add("SKU-3", 5)
        guest.add("SKU-4", 2)

        self.merge_cart(user, guest, catalog)
        self.report.equal("merge suma y capa SKU-1", self.cart_qty(cart_id, 1, None), 4)
        self.report.equal("merge suma y capa SKU-2", self.cart_qty(cart_id, 2, None), 10)
        self.report.equal("merge agrega SKU-3 capado", self.cart_qty(cart_id, 3, None), 3)
        self.report.equal("merge respeta variante", self.cart_qty(cart_id, 4, 7), 3)
        self.report.equal("merge limpia carrito público", len(guest), 0)

    def test_guest_order(self) -> None:
        before = self.conn.execute("SELECT COUNT(*) FROM app_user").fetchone()[0]
        order_id = self.add_order(
            "guest-order-1", user_id=None, contact_email="guest@example.com", tracking=b"track-1"
        )
        self.report.check("orden de invitado creada", order_id > 0)
        after = self.conn.execute("SELECT COUNT(*) FROM app_user").fetchone()[0]
        self.report.equal("checkout invitado no crea app_user", after, before)

        self.add_order_item(
            order_id, product_id=1, sku="SKU-1", name="Producto 1", unit_price_clp=1000, qty=2
        )
        self.report.equal(
            "orden guarda snapshot de ítem",
            self.conn.execute(
                "SELECT sku FROM shop_order_item WHERE order_id = ?", (order_id,)
            ).fetchone()[0],
            "SKU-1",
        )

        try:
            self.add_order("guest-order-empty", user_id=None, contact_email="")
        except sqlite3.IntegrityError:
            self.report.check("contact_email vacío rechazado", True)
        else:
            self.report.fail("contact_email vacío rechazado")

        try:
            self.add_order("guest-order-null", user_id=None, contact_email=None)
        except sqlite3.IntegrityError:
            self.report.check("contact_email nulo rechazado", True)
        else:
            self.report.fail("contact_email nulo rechazado")

        try:
            self.add_order(
                "guest-order-dup-track", user_id=None, contact_email="other@example.com", tracking=b"track-1"
            )
        except sqlite3.IntegrityError:
            self.report.check("tracking token hash único", True)
        else:
            self.report.fail("tracking token hash único")

        try:
            self.add_order(
                "guest-order-bad-status", user_id=None, contact_email="other@example.com", status="lost"
            )
        except sqlite3.IntegrityError:
            self.report.check("estado de orden inválido rechazado", True)
        else:
            self.report.fail("estado de orden inválido rechazado")

        try:
            self.add_order_item(
                order_id, product_id=2, sku="SKU-2", name="Producto 2",
                unit_price_clp=1000, qty=3, line_total_clp=999
            )
        except sqlite3.IntegrityError:
            self.report.check("line_total inconsistente rechazado", True)
        else:
            self.report.fail("line_total inconsistente rechazado")

        try:
            self.add_order_item(
                order_id, product_id=2, sku="SKU-2", name="Producto 2",
                unit_price_clp=1000, qty=0
            )
        except sqlite3.IntegrityError:
            self.report.check("cantidad cero en orden rechazada", True)
        else:
            self.report.fail("cantidad cero en orden rechazada")

        self.conn.execute(
            "INSERT INTO shop_order_status_history(order_id, status, note, created_at) "
            "VALUES (?, 'paid', 'pago simulado', ?)",
            (order_id, NOW),
        )
        self.report.equal(
            "historial de estado creado",
            self.conn.execute(
                "SELECT COUNT(*) FROM shop_order_status_history WHERE order_id = ?", (order_id,)
            ).fetchone()[0],
            1,
        )

        # Reclamo de la orden por el invitado al crear cuenta con el mismo email.
        claim_user = self.add_user("guest-claim", "guest@example.com")
        self.conn.execute(
            "UPDATE shop_order SET user_id = ?, updated_at = ? WHERE id = ?",
            (claim_user, NOW, order_id),
        )
        row = self.conn.execute(
            "SELECT user_id, contact_email FROM shop_order WHERE id = ?", (order_id,)
        ).fetchone()
        self.report.equal("orden de invitado se vincula a la cuenta", row[0], claim_user)
        self.report.equal("contact_email se conserva al vincular", row[1], "guest@example.com")

        # Borrar la cuenta no borra la orden: user_id queda NULL y contact_email se conserva.
        self.conn.execute("DELETE FROM app_user WHERE id = ?", (claim_user,))
        row = self.conn.execute(
            "SELECT user_id, contact_email FROM shop_order WHERE id = ?", (order_id,)
        ).fetchone()
        self.report.equal("orden sobrevive al borrado del usuario", row[0], None)
        self.report.equal("contact_email sobrevive al borrado", row[1], "guest@example.com")
        self.report.equal(
            "ítems de la orden sobreviven",
            self.conn.execute(
                "SELECT COUNT(*) FROM shop_order_item WHERE order_id = ?", (order_id,)
            ).fetchone()[0],
            1,
        )

        self.conn.execute("DELETE FROM shop_order WHERE id = ?", (order_id,))
        self.report.equal(
            "borrar orden borra sus ítems",
            self.conn.execute(
                "SELECT COUNT(*) FROM shop_order_item WHERE order_id = ?", (order_id,)
            ).fetchone()[0],
            0,
        )

    def test_registered_order_and_audit(self) -> None:
        user = self.add_user("registered-order", "registered@example.com")
        order_id = self.add_order(
            "registered-order-1", user_id=user, contact_email="registered@example.com"
        )
        self.conn.execute(
            "INSERT INTO audit_log(actor_user_id, action, target_type, target_id, created_at) "
            "VALUES (?, 'order.create', 'shop_order', ?, ?)",
            (user, str(order_id), NOW),
        )
        self.conn.execute("DELETE FROM app_user WHERE id = ?", (user,))
        row = self.conn.execute(
            "SELECT user_id, contact_email FROM shop_order WHERE id = ?", (order_id,)
        ).fetchone()
        self.report.equal("orden registrada sobrevive con user_id NULL", row[0], None)
        self.report.equal("contact_email de registrado sobrevive", row[1], "registered@example.com")
        audit = self.conn.execute(
            "SELECT actor_user_id FROM audit_log WHERE target_id = ?", (str(order_id),)
        ).fetchone()
        self.report.equal("audit_log conserva la fila y anula actor", audit[0], None)

    def test_fk_integrity(self) -> None:
        violations = self.conn.execute("PRAGMA foreign_key_check").fetchall()
        self.report.equal("foreign_key_check sin violaciones", violations, [])


def main() -> int:
    print("NullStore DB simulation")
    print(f"Auth schema:     {AUTH_SQL}")
    print(f"Commerce schema: {COMMERCE_SQL}")
    tmpdir = Path(tempfile.mkdtemp(prefix="nullstore-sim-"))
    db_path = tmpdir / "nullstore-sim.db"
    print(f"SQLite temporal:  {db_path}")
    report = Report()
    sim = Simulation(db_path, report)
    try:
        sim.apply_schema()
        sim.test_schema()
        sim.test_identity_constraints()
        sim.test_sessions_mfa()
        sim.test_recovery()
        sim.test_guest_cart_limit()
        sim.test_private_cart()
        sim.test_merge()
        sim.test_guest_order()
        sim.test_registered_order_and_audit()
        sim.test_fk_integrity()
    finally:
        sim.conn.close()
    return report.summary()


if __name__ == "__main__":
    raise SystemExit(main())