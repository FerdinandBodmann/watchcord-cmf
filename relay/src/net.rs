//! Blocking websocket helpers shared by the gateway and QR login.
use std::net::TcpStream;
use std::time::Duration;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

pub type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

pub fn connect(url: &str, origin: Option<&str>) -> Result<Ws, String> {
    use tungstenite::client::IntoClientRequest;
    let mut req = url.into_client_request().map_err(|e| e.to_string())?;
    req.headers_mut().insert("User-Agent", crate::discord::UA.parse().unwrap());
    if let Some(o) = origin {
        req.headers_mut().insert("Origin", o.parse().unwrap());
    }
    // READY for big accounts is several MB.
    let cfg = tungstenite::protocol::WebSocketConfig::default().max_message_size(Some(256 << 20)).max_frame_size(Some(128 << 20));
    let (ws, _) = tungstenite::client::connect_with_config(req, Some(cfg), 3).map_err(|e| e.to_string())?;
    let tcp = match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => s.get_ref(),
        _ => return Ok(ws),
    };
    // Short read timeout so one thread can both read and send heartbeats.
    tcp.set_read_timeout(Some(Duration::from_millis(400))).map_err(|e| e.to_string())?;
    Ok(ws)
}

/// Ok(None) = nothing arrived before the read timeout.
pub fn read(ws: &mut Ws) -> Result<Option<Message>, String> {
    match ws.read() {
        Ok(m) => Ok(Some(m)),
        Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub fn send(ws: &mut Ws, v: &serde_json::Value) -> Result<(), String> {
    ws.send(Message::text(v.to_string())).map_err(|e| e.to_string())
}
