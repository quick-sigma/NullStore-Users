/**
 * qa-test-guard — Hook de OpenCode para el agente "qa".
 *
 * Objetivo: que el agente QA solo pueda crear/editar archivos de testing.
 * Se registra en `tool.execute.before` para TODAS las sesiones, pero solo
 * actúa cuando la sesión pertenece al agente `qa`. Así el agente principal
 * (build/plan) y los demás agentes no se ven afectados.
 *
 * Defensa en profundidad:
 *   1. Permisos nativos del agente `qa` (opencode.json / qa.md) niegan src/**.
 *   2. Este hook bloquea edit/write/patch sobre rutas no permitidas.
 *   3. Este hook bloquea comandos shell que reescriben código por bypass.
 *
 * No es un sandbox perfecto: un shell arbitrario siempre puede escapar
 * (python -c, heredocs, binarios propios). Por eso el prompt del agente
 * también prohíbe implementar producción y el agente no debe tener shell
 * libre. Este hook cubre los caminos normales de edición.
 */

import path from "node:path"

const ALLOWED_DIRS = ["tests", "benches"]
const ALLOWED_SIM_FILES = [/^simulation\/[^/]+\.py$/, /^simulation\/README\.md$/]
const MUTATING_TOOLS = new Set(["edit", "write", "patch", "apply_patch", "multiedit", "multi_edit"])
const SHELL_TOOLS = new Set(["shell", "bash", "terminal"])
const SHELL_SAFE_DEVICES = new Set(["/dev/null", "/dev/stdout", "/dev/stderr", "/dev/zero"])

class QaGuardError extends Error {
  constructor(message) {
    super(message)
    this.name = "QaGuardError"
  }
}

function stripQuotes(value) {
  const text = String(value ?? "").trim()
  if ((text.startsWith("'") && text.endsWith("'")) || (text.startsWith('"') && text.endsWith('"'))) {
    return text.slice(1, -1)
  }
  return text
}

function normalize(value) {
  return String(value ?? "").replace(/\\/g, "/").replace(/^\.\//, "")
}

/** Ruta relativa a la raíz del proyecto, normalizada. Puede empezar por "..". */
export function relativeTarget(target, base) {
  let value = stripQuotes(target)
  if (!value || value === "-") return ""
  if (value.startsWith("file://")) {
    try {
      value = decodeURIComponent(new URL(value).pathname)
    } catch {
      return ""
    }
  }
  const absolute = path.isAbsolute(value) ? path.normalize(value) : path.resolve(base, value)
  return normalize(path.relative(base, absolute))
}

/** Solo tests/**, benches/** y simulation/*.py + simulation/README.md. */
export function isAllowedTarget(relative) {
  const rel = normalize(relative)
  if (!rel || rel === ".." || rel.startsWith("../") || path.isAbsolute(rel)) return false
  for (const dir of ALLOWED_DIRS) {
    if (rel === dir || rel.startsWith(dir + "/")) return true
  }
  return ALLOWED_SIM_FILES.some((pattern) => pattern.test(rel))
}

/** Rutas que el shell puede escribir: las de tests + target/, /tmp/ y dispositivos seguros. */
export function isAllowedShellPath(target, base) {
  const value = stripQuotes(target)
  if (!value || value.startsWith("&")) return true
  const absolute = path.isAbsolute(value) ? path.normalize(value) : path.resolve(base, value)
  if (SHELL_SAFE_DEVICES.has(absolute) || absolute.startsWith("/dev/fd/")) return true
  if (absolute === "/tmp" || absolute.startsWith("/tmp/")) return true
  const rel = normalize(path.relative(base, absolute))
  if (rel === "target" || rel.startsWith("target/")) return true
  return isAllowedTarget(rel)
}

function guardError(detail) {
  return new QaGuardError(
    "[qa-test-guard] Bloqueado: el agente QA solo puede crear o modificar tests. " +
      detail +
      " Permitido: tests/**, benches/**, simulation/*.py, simulation/README.md. " +
      "Si necesitas tocar codigo de produccion, pide autorizacion explicita al usuario.",
  )
}

export function assertAllowedTarget(relative, tool) {
  if (!isAllowedTarget(relative)) {
    throw guardError(`Intento de ${tool || "edicion"} sobre "${relative || "(sin ruta)"}".`)
  }
}

function targetsFromInput(input) {
  if (!input || typeof input !== "object") return []
  const targets = []
  const singleKeys = ["filePath", "file_path", "path", "target", "filename", "file"]
  for (const key of singleKeys) {
    const value = input[key]
    if (typeof value === "string" && value.trim()) {
      targets.push(value)
      break
    }
  }
  const patchText = ["patchText", "patch", "diff"].map((key) => input[key]).find((value) => typeof value === "string")
  if (patchText) {
    for (const line of patchText.split(/\r?\n/)) {
      const match =
        line.match(/^\*\*\*\s+(?:Update|Add|Delete) File:\s*(.+?)\s*$/) ||
        line.match(/^(?:\+\+\+|---)\s+(?:[ab]\/)?(.+?)\s*$/)
      if (!match) continue
      const candidate = match[1].trim()
      if (!candidate || candidate === "/dev/null") continue
      targets.push(candidate)
    }
  }
  return [...new Set(targets)]
}

function checkRedirects(command, base) {
  for (const match of command.matchAll(/(?:^|[^>])>>?\s*([^\s;&|]+)/g)) {
    const target = match[1]
    if (!target || target.startsWith("&") || /^\d+$/.test(target)) continue
    if (!isAllowedShellPath(target, base)) {
      throw guardError(`Redireccion de shell a ruta no permitida: "${target}".`)
    }
  }
}

/** Bloquea atajos de shell que reescriben archivos fuera de tests/. */
export function checkShellCommand(command, base) {
  if (typeof command !== "string" || !command.trim()) return
  const text = command

  // Se evalua cada comando encadenado por separado para que un "--check" en un
  // segmento no "blanquee" un "cargo fmt" peligroso en otro.
  const segments = text.split(/\s*(?:&&|\|\||;|\|)\s*/).filter(Boolean)

  for (const segment of segments) {
    if (/\bcargo\s+fmt\b/.test(segment) && !/^cargo\s+fmt(?:\s+--all)?\s+(?:--\s+)?--check\b/.test(segment)) {
      throw guardError("'cargo fmt' reescribe src/; usa 'cargo fmt --check'.")
    }
    if (/\bcargo\s+clippy\b[^\n]*--fix\b/.test(segment)) {
      throw guardError("'cargo clippy --fix' reescribe codigo; usa clippy sin --fix.")
    }
    if (/\bcargo\s+fix\b/.test(segment) && !/--dry-run\b/.test(segment)) {
      throw guardError("'cargo fix' reescribe codigo; usa 'cargo fix --dry-run' o pide autorizacion.")
    }
    if (/(?:^|[;&|]\s*)git\s+(?:add|commit|checkout|restore|reset|clean|apply|stash|push|merge|rebase|cherry-pick|revert|rm|mv)\b/.test(segment)) {
      throw guardError("El agente QA no modifica el arbol ni el historial de git.")
    }
    if (/(?:^|[;&|]\s*)(sed\s+-i|perl\s+-[a-z]*i|tee\b|truncate\b|dd\b|chmod\b|chown\b)/.test(segment)) {
      throw guardError("Comando de escritura directa bloqueado; usa edit/write sobre tests/.")
    }

    for (const match of segment.matchAll(/(?:^|[;&|]\s*)(cp|mv|rm|touch)\s+([^;&|]+)/g)) {
      const verb = match[1]
      const args = match[2].match(/(?:'[^']*'|"[^"]*"|\S+)/g) || []
      for (const raw of args) {
        if (raw.startsWith("-")) continue
        if (!isAllowedShellPath(raw, base)) {
          throw guardError(`${verb} sobre ruta no permitida: "${stripQuotes(raw)}".`)
        }
      }
    }
  }

  checkRedirects(text, base)
}

/** Punto de entrada comun para V1 y V2. */
export function checkToolCall(tool, input, base) {
  const name = String(tool ?? "")
  if (SHELL_TOOLS.has(name)) {
    checkShellCommand(input?.command, base)
    return
  }
  if (!MUTATING_TOOLS.has(name)) return
  for (const target of targetsFromInput(input)) {
    assertAllowedTarget(relativeTarget(target, base), name)
  }
}

async function isQaSession(ctx, sessionID) {
  if (!sessionID) return false
  try {
    const raw = await ctx.session.get({ sessionID })
    const session = raw?.data ?? raw
    const agent = session?.agent ?? session?.agentID ?? session?.agent_id
    return typeof agent === "string" && (agent === "qa" || agent.startsWith("qa/") || agent.startsWith("qa-"))
  } catch {
    // Fail open: si no se puede identificar la sesion, no bloqueamos a otros agentes.
    return false
  }
}

export default {
  id: "qa-test-guard",

  async setup(ctx) {
    const base = ctx?.location?.directory ?? process.cwd()
    const registration = await ctx.tool.hook("execute.before", async (call) => {
      if (!(await isQaSession(ctx, call?.sessionID))) return
      checkToolCall(call?.tool, call?.input, base)
    })
    return () => registration.dispose()
  },

  async server(pluginInput) {
    const base = pluginInput?.directory ?? process.cwd()
    return {
      "tool.execute.before": async (input, output) => {
        const sessionID = input?.sessionID
        if (!sessionID) return
        let isQa = false
        try {
          const response = await pluginInput?.client?.session?.get?.({ path: { id: sessionID } })
          const session = response?.data ?? response
          const agent = session?.agent ?? session?.agentID ?? session?.agent_id
          isQa = agent === "qa" || (typeof agent === "string" && agent.startsWith("qa/"))
        } catch {
          return
        }
        if (!isQa) return
        checkToolCall(input?.tool, output?.args, base)
      },
    }
  },
}
