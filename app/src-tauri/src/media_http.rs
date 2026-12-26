//! Lokal media fayllarni (video/audio) localhost HTTP orqali uzatish.
//! macOS WKWebView'da Tauri asset protokoli (WKURLSchemeTaskImpl) bekor qilingan Range so'rovlarida
//! SIGABRT bilan qulashi mumkin; oddiy localhost HTTP oqimi bu muammoni butunlay bartaraf etadi.
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// Lokal media serverni ishga tushiradi va asosiy URL'ni qaytaradi.
pub fn start(base: &Path) -> std::io::Result<String> {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = std_listener.local_addr()?.port();
    std_listener.set_nonblocking(true)?;
    let token = uuid::Uuid::new_v4().to_string();
    let url = format!("{}://127.0.0.1:{port}/{token}", "http");
    let base = base.to_path_buf();
    let expected_prefix = format!("/{token}");

    tauri::async_runtime::spawn(async move {
        let Ok(listener) = TcpListener::from_std(std_listener) else { return };
        loop {
            let Ok((stream, _)) = listener.accept().await else { continue };
            let base = base.clone();
            let prefix = expected_prefix.clone();
            tauri::async_runtime::spawn(async move {
                let _ = handle(stream, &base, &prefix).await;
            });
        }
    });
    Ok(url)
}

async fn handle(stream: TcpStream, base: &Path, expected_prefix: &str) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).await? == 0 {
        return Ok(());
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    let mut range_hdr: Option<String> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                range_hdr = Some(v.trim().to_string());
            }
        }
    }

    let mut stream = reader.into_inner();
    if method != "GET" && method != "HEAD" {
        return send_status(&mut stream, "405 Method Not Allowed").await;
    }

    let (path_part, query) = target.split_once('?').unwrap_or((target, ""));
    if path_part != expected_prefix {
        return send_status(&mut stream, "403 Forbidden").await;
    }

    let raw_path = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("p="))
        .map(percent_decode)
        .unwrap_or_default();
    if raw_path.is_empty() {
        return send_status(&mut stream, "400 Bad Request").await;
    }

    let Some(file_path) = resolve_allowed(base, Path::new(&raw_path)) else {
        return send_status(&mut stream, "403 Forbidden").await;
    };

    let Ok(mut file) = tokio::fs::File::open(&file_path).await else {
        return send_status(&mut stream, "404 Not Found").await;
    };
    let len = file.metadata().await?.len();
    let mime = content_type(&file_path);

    let (status, start, end) = if let Some(rh) = range_hdr.as_deref() {
        match parse_range(rh, len) {
            Some((s, e)) => ("206 Partial Content", s, e),
            None => {
                let hdr = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(hdr.as_bytes()).await?;
                return Ok(());
            }
        }
    } else if len == 0 {
        ("200 OK", 0, 0)
    } else {
        ("200 OK", 0, len - 1)
    };

    let chunk_len = if len == 0 { 0 } else { end - start + 1 };
    let mut hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nContent-Length: {chunk_len}\r\nCache-Control: no-store\r\nConnection: close\r\n"
    );
    if status.starts_with("206") {
        hdr.push_str(&format!("Content-Range: bytes {start}-{end}/{len}\r\n"));
    }
    hdr.push_str("\r\n");
    stream.write_all(hdr.as_bytes()).await?;

    if method == "HEAD" || chunk_len == 0 {
        return Ok(());
    }

    if start > 0 {
        file.seek(SeekFrom::Start(start)).await?;
    }
    let mut remaining = chunk_len;
    let mut buf = vec![0u8; 64 * 1024];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        let n = file.read(&mut buf[..want]).await?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n]).await?;
        remaining -= n as u64;
    }
    Ok(())
}

async fn send_status(stream: &mut TcpStream, status: &str) -> std::io::Result<()> {
    let hdr = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(hdr.as_bytes()).await
}

fn resolve_allowed(base: &Path, req: &Path) -> Option<PathBuf> {
    let canon = std::fs::canonicalize(req).ok()?;
    if !canon.is_file() {
        return None;
    }
    for sub in ["users", "voices"] {
        if let Ok(root) = std::fs::canonicalize(base.join(sub)) {
            if canon.starts_with(&root) {
                return Some(canon);
            }
        }
    }
    None
}

fn parse_range(hdr: &str, len: u64) -> Option<(u64, u64)> {
    if len == 0 {
        return None;
    }
    let spec = hdr.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    if a.is_empty() {
        let suffix: u64 = b.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = len.saturating_sub(suffix);
        Some((start, len - 1))
    } else {
        let start: u64 = a.trim().parse().ok()?;
        if start >= len {
            return None;
        }
        let end = if b.trim().is_empty() {
            len - 1
        } else {
            b.trim().parse::<u64>().ok()?.min(len - 1)
        };
        (start <= end).then_some((start, end))
    }
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" | "aac" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        _ => "application/octet-stream",
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parsing_handles_standard_forms() {
        assert_eq!(parse_range("bytes=0-1", 100), Some((0, 1)));
        assert_eq!(parse_range("bytes=50-", 100), Some((50, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=0-999", 100), Some((0, 99)));
        assert_eq!(parse_range("bytes=100-120", 100), None);
        assert_eq!(parse_range("bytes=50-10", 100), None);
    }

    #[test]
    fn percent_decode_utf8_and_spaces() {
        assert_eq!(percent_decode("/Users/a%20b/video%201.mp4"), "/Users/a b/video 1.mp4");
        assert_eq!(percent_decode("o%27zbek%20%D0%BF%D1%80.mp4"), "o'zbek пр.mp4");
    }
}
