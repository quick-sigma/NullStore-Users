use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use nullstore_users::{AppState, app_with_state};

/// Sondeo de salud para imagenes sin shell (scratch): el propio binario
/// hace GET /health y sale con 0 (200) o 1 (cualquier otro resultado).
/// Lo usan el HEALTHCHECK de compose y los probes de readiness.
fn healthcheck_once(port: &str) -> bool {
    let addr = format!("127.0.0.1:{port}");
    let Ok(mut stream) = TcpStream::connect(&addr) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    if stream
        .write_all(b"GET /health HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buf = [0_u8; 512];
    match stream.read(&mut buf) {
        Ok(read) if read > 0 => String::from_utf8_lossy(&buf[..read]).contains(" 200 "),
        _ => false,
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().any(|arg| arg == "--healthcheck") {
        let port = std::env::var("PORT").unwrap_or_else(|_| "3000".to_owned());
        std::process::exit(if healthcheck_once(&port) { 0 } else { 1 });
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "nullstore_users=info".into()),
        )
        .init();

    let port = std::env::var("PORT").unwrap_or_else(|_| "3000".to_owned());
    let addr = format!("0.0.0.0:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;

    tracing::info!("escuchando en http://{addr}");

    axum::serve(listener, app_with_state(AppState::from_env())).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::healthcheck_once;
    use std::io::{Read, Write};

    #[test]
    fn healthcheck_detecta_200_y_puerto_cerrado() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port().to_string();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0_u8; 512];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        });
        assert!(healthcheck_once(&port));
        server.join().expect("hilo servidor");
        // Puerto recien liberado por el listener principal: cerrado.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind 2");
        let closed_port = closed.local_addr().expect("addr 2").port().to_string();
        drop(closed);
        assert!(!healthcheck_once(&closed_port));
    }
}
