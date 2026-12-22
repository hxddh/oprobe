//! A save reserves about the room its file takes (its own test binary: it lowers the process's
//! file-size limit, which would fail the saves of tests running beside it).
#![cfg(target_os = "linux")]

use opendal_core::Operator;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A keep-alive HTTP/1.1 server on loopback that answers every request with 16 bytes.
async fn http_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
                loop {
                    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                        continue;
                    };
                    buf.drain(..end + 4);
                    let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 16\r\n\r\n0123456789abcdef";
                    if sock.write_all(answer).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    format!("http://{addr}")
}

/// v11.2 review: every row was sized at the most its fields can take, so a profile of small
/// GETs reserved over four times its file, and a save failed on a disk with room for it.
#[tokio::test]
async fn a_save_reserves_about_what_its_file_takes() {
    let endpoint = http_server().await;
    // Room for every row: past the default 10 000 a random sample is kept, and two files of
    // the same traffic differ by more than what this test tells apart.
    let cfg = oprobe_trace::Config::default().https(false).proxy(None);
    let (layer, handle) = oprobe_trace::layer(cfg.max_rows(100_000));
    let op = Operator::new(opendal_service_http::Http::default().endpoint(&endpoint))
        .unwrap()
        .layer(layer);
    let gets = || async {
        for i in 0..12_000 {
            assert_eq!(op.read(&format!("k{i}")).await.unwrap().len(), 16);
        }
    };
    let path =
        std::env::temp_dir().join(format!("oprobe-trace-room-{}.oprobe", std::process::id()));
    gets().await;
    handle.save_and_reset(&path).unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    assert!(len > 1 << 20, "{len} bytes");
    // The same traffic again, on a disk with half as much again and 1 MiB to spare.
    gets().await;
    let set_limit = |bytes: libc::rlim_t| {
        let lim = libc::rlimit {
            rlim_cur: bytes,
            rlim_max: libc::RLIM_INFINITY,
        };
        // SAFETY: plain libc calls with valid arguments.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &lim) }, 0);
    };
    // SAFETY: ignoring a signal (writing past the limit fails with EFBIG instead).
    unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
    set_limit(len + len / 2 + (1 << 20));
    let saved = handle.save_and_reset(&path);
    set_limit(libc::RLIM_INFINITY);
    let again = std::fs::metadata(&path).unwrap().len();
    let text = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    saved.unwrap_or_else(|e| panic!("a {len}-byte profile did not fit in 1.5 times that: {e}"));
    assert!(again.abs_diff(len) < len / 10, "{again} vs {len}");
    let doc: serde_json::Value = serde_json::from_slice(&text).unwrap();
    assert_eq!(doc["rows"]["ops"].as_array().unwrap().len(), 12_000);
}
