//! Binary fixtures use byte i % 256. CRCs were independently calculated
//! with the Castagnoli polynomial. These responses never contain credentials.
use super::*;
use std::net::TcpStream;

const CHUNK: usize = 1024 * 1024;

pub(super) fn serve(stream: &mut TcpStream, target: &str, request: &str) {
    let name = target
        .split('?')
        .next()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    let (size, crc) = match name {
        "large" => (17 * CHUNK + 7, "kngERg=="),
        "changed" | "broken" | "small" => (CHUNK + 7, "4z8q0A=="),
        "empty" => (0, "AAAAAA=="),
        "wrong-crc" => (7, "AAAAAA=="),
        "invalid-hash" => (7, "AAAAAAAA"),
        _ => (7, "o1ntTA=="),
    };
    if !target.contains("alt=media") {
        let extra = match name {
            "encrypted" => r#","customerEncryption":{"keySha256":"fake"}"#,
            "gzip" => r#","contentEncoding":"gzip""#,
            _ => "",
        };
        let body = format!(
            r#"{{"bucket":"binary","name":"{name}","size":"{size}","generation":"42","crc32c":"{crc}"{extra}}}"#
        );
        let _=write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
        return;
    }
    let range = request
        .lines()
        .find_map(|s| s.strip_prefix("Range: bytes="))
        .unwrap();
    let (start, last) = range.split_once('-').unwrap();
    let start = start.parse::<usize>().unwrap();
    let last = last.parse::<usize>().unwrap();
    assert!(last >= start && last < size && last - start < CHUNK);
    let n = last - start + 1;
    if name == "broken" && start > 0 {
        return;
    }
    let generation = if name == "changed" && start > 0 {
        43
    } else {
        42
    };
    let header = if name == "wrong-range" {
        "bytes 3-6/7".to_string()
    } else {
        format!("bytes {start}-{last}/{size}")
    };
    let status = if name == "full" { 200 } else { 206 };
    let _=write!(stream,"HTTP/1.1 {status} Response\r\nContent-Type: application/octet-stream\r\nContent-Range: {header}\r\nX-Goog-Generation: {generation}\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n");
    let data = (start..=last).map(|i| i as u8).collect::<Vec<_>>();
    let _ = stream.write_all(&data);
}

fn run(m: &Mock, cmd: &str) -> std::process::Output {
    m.client(rush_bin()).args(["-c", cmd]).output().unwrap()
}

#[test]
fn media_larger_than_rpc_budget_is_binary_exact_and_generation_pinned() {
    let Some(m) = Mock::start("022-binary") else {
        return;
    };
    let out = run(&m, "gsutil cat gs://binary/large > data");
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    let data = fs::read(m.dir.join("data")).unwrap();
    assert_eq!(data.len(), 17 * CHUNK + 7);
    assert!(data.iter().enumerate().all(|(i, b)| *b == i as u8));
    let log = m.log.lock().unwrap();
    assert_eq!(log.len(), 19);
    assert!(log[0].contains("projection=noAcl"));
    for (index, r) in log[1..].iter().enumerate() {
        let start = index * CHUNK;
        let end = (start + CHUNK).min(data.len()) - 1;
        assert!(r.starts_with("GET /storage/v1/b/binary/o/large?alt=media&generation=42 "));
        assert!(r.contains(&format!("Range: bytes={start}-{end}\r\n")));
        assert!(r.contains("Accept-Encoding: identity"));
        assert!(r.contains("Bearer ya29.fake_cloud"));
    }
}

#[test]
fn binary_ranges_boundaries_backpressure_and_errors() {
    let Some(m) = Mock::start("022-ranges") else {
        return;
    };
    for (cmd, expected) in [
        ("gsutil cat gs://binary/empty", vec![]),
        ("gsutil cat gs://binary/full", (0..7).collect()),
        ("gsutil cat -r 2-5 gs://binary/object", (2..6).collect()),
        ("gsutil cat -r -3 gs://binary/object", (4..7).collect()),
        ("gsutil cat -r 4- gs://binary/object", (4..7).collect()),
        ("gsutil cat -r 9- gs://binary/object", vec![]),
        ("gsutil cat -r 0-0 'gs://binary/object#42'", vec![0]),
    ] {
        let out = run(&m, cmd);
        assert!(out.status.success(), "{cmd} {out:?}");
        assert_eq!(out.stdout, expected, "{cmd}");
        assert!(out.stderr.is_empty());
    }
    let header = run(&m, "gsutil cat -h gs://binary/object 2>&1");
    assert_eq!(
        header.stdout,
        b"==> gs://binary/object <==\n\x00\x01\x02\x03\x04\x05\x06"
    );
    let piping = run(&m, "verb=cat; gsutil \"$verb\" gs://binary/small | cat");
    assert!(piping.status.success());
    assert_eq!(piping.stdout.len(), CHUNK + 7);
    assert!(piping.stdout.iter().enumerate().all(|(i, b)| *b == i as u8));
    let truncated = run(
        &m,
        "set -o pipefail; gsutil cat gs://binary/large | head -n 1",
    );
    assert_eq!(truncated.status.code(), Some(141), "{:?}", truncated.stderr);
    assert_eq!(truncated.stdout, (0..=10).collect::<Vec<u8>>());
    assert_eq!(
        m.log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains("/large?alt=media"))
            .count(),
        1
    );
    for name in ["broken", "changed", "wrong-range", "wrong-crc"] {
        let count = m.log.lock().unwrap().len();
        let out = run(&m, &format!("gsutil cat gs://binary/{name}"));
        let partial = matches!(name, "broken" | "changed");
        assert_eq!(out.status.code(), Some(1), "{name}");
        assert_eq!(out.stdout.len(), if partial { CHUNK } else { 0 });
        assert!(!out.stderr.is_empty());
        assert_eq!(
            m.log.lock().unwrap().len() - count,
            if partial { 3 } else { 2 },
            "replayed {name}"
        );
    }
    for cmd in [
        "gsutil cat gs://binary/invalid-hash",
        "gsutil cat gs://binary/encrypted",
        "gsutil cat gs://binary/gzip",
        "gsutil cat -r 3-0 gs://binary/object",
        "gsutil cat gs://binary/dir/",
        "gsutil cat gs://binary/object gs://binary/other",
    ] {
        let out = run(&m, cmd);
        assert_eq!(out.status.code(), Some(125), "{cmd}");
        assert!(out.stdout.is_empty());
    }
}
