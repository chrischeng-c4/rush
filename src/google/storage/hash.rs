//! Local gsutil MD5 checksums. This is the file integrity format exposed
//! by gsutil, never a token signature, password hash or authentication step.
use crate::google::{local, CliOutput};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

pub(crate) struct FileHash<'a> {
    file: &'a str,
    quiet: bool,
    hex: bool,
}

pub(crate) fn parse(args: &[String]) -> Option<FileHash<'_>> {
    let quiet = args.first()?.as_str() == "-q";
    let args = &args[usize::from(quiet)..];
    let (file, args) = args.split_last()?;
    if file.is_empty()
        || file.starts_with('-')
        || file.contains([':', '?', '*', '[', ']', '#', '\n', '\r'])
    {
        return None;
    }
    let (verb, flags) = args.split_first()?;
    if verb != "hash" {
        return None;
    }
    let hex = match flags {
        [flag] if flag == "-m" => false,
        [flag] if matches!(flag.as_str(), "-hm" | "-mh") => true,
        [a, b] if matches!((a.as_str(), b.as_str()), ("-h", "-m") | ("-m", "-h")) => true,
        _ => return None,
    };
    Some(FileHash { file, quiet, hex })
}

impl FileHash<'_> {
    pub(crate) fn run(&self) -> Option<CliOutput> {
        if crate::sys::isatty(1) || crate::sys::isatty(2) {
            return None;
        }
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(self.file)
            .ok()?;
        let m = f.metadata().ok()?;
        // Slow, non-quiet operations have periodic progress updates. Keep
        // those with the upstream implementation.
        if !m.is_file() || (!self.quiet && m.len() > 1024 * 1024) {
            return None;
        }
        let mut reader = (&mut f).take(m.len());
        let digest = md5(&mut reader)?;
        if reader.limit() != 0 {
            return None;
        }
        let end = f.metadata().ok()?;
        if end.len() != m.len() || end.modified().ok() != m.modified().ok() {
            return None;
        }
        let (style, hash) = if self.hex {
            use std::fmt::Write;
            let mut s = String::with_capacity(32);
            for byte in digest {
                let _ = write!(s, "{byte:02x}");
            }
            ("hex", s)
        } else {
            (
                "base64",
                String::from_utf8(crate::tools::base64_encode(&digest))
                    .ok()?
                    .trim_end()
                    .to_string(),
            )
        };
        let stdout = format!(
            "Hashes [{style}] for {}:\n\tHash (md5):\t\t{hash}\n",
            self.file
        );
        let stderr = if self.quiet {
            String::new()
        } else {
            progress(m.len())
        };
        Some(local(0, stdout, stderr))
    }
}

fn progress(size: u64) -> String {
    let (scale, unit) = if size >= 1024 * 1024 {
        (1048576.0, "MiB")
    } else if size >= 1024 {
        (1024.0, "KiB")
    } else {
        (1.0, "B")
    };
    let value = format!("{:.1} {unit}", size as f64 / scale);
    let start = format!("/ [0 files][    0.0 B/{value:>9}]");
    let end = format!("/ [1 files][{value:>9}/{value:>9}]");
    let count = if size == 0 {
        String::new()
    } else {
        format!("/{value}")
    };
    let summary = format!("Operation completed over 1 objects{count}.");
    format!("{start:<80}\r{end:<80}\r\n{summary:<81}\n")
}

// RFC 1321, sections 3.1–3.5. Process whole blocks without buffering the file.
fn md5(mut reader: impl Read) -> Option<[u8; 16]> {
    let mut h = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut buf = [0u8; 16384];
    let mut used = 0;
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf[used..]).ok()?;
        if n == 0 {
            break;
        }
        total = total.wrapping_add(n as u64);
        used += n;
        let consumed = used / 64 * 64;
        for block in buf[..consumed].as_chunks::<64>().0 {
            compress(&mut h, block)
        }
        buf.copy_within(consumed..used, 0);
        used -= consumed;
    }
    let padded = if used < 56 { 64 } else { 128 };
    buf[used] = 0x80;
    buf[used + 1..padded - 8].fill(0);
    buf[padded - 8..padded].copy_from_slice(&total.wrapping_mul(8).to_le_bytes());
    for block in buf[..padded].as_chunks::<64>().0 {
        compress(&mut h, block)
    }
    let mut result = [0u8; 16];
    for (chunk, n) in result.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        chunk.copy_from_slice(&n.to_le_bytes())
    }
    Some(result)
}

fn compress(h: &mut [u32; 4], data: &[u8]) {
    const SHIFT: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut words = [0u32; 16];
    for (dest, src) in words.iter_mut().zip(data.as_chunks::<4>().0) {
        *dest = u32::from_le_bytes(*src);
    }
    let [mut a, mut b, mut c, mut d] = *h;
    for (i, k) in K.into_iter().enumerate() {
        let (f, j) = match i / 16 {
            0 => ((b & c) | (!b & d), i),
            1 => ((b & d) | (c & !d), (5 * i + 1) % 16),
            2 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), (7 * i) % 16),
        };
        let step = a
            .wrapping_add(f)
            .wrapping_add(k)
            .wrapping_add(words[j])
            .rotate_left(SHIFT[i / 16][i % 4]);
        (a, b, c, d) = (d, b.wrapping_add(step), b, c);
    }
    for (v, sum) in h.iter_mut().zip([a, b, c, d]) {
        *v = v.wrapping_add(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn md5_boundaries_and_short_reads() {
        struct Small(std::io::Cursor<Vec<u8>>);
        impl Read for Small {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(&mut buf[..7])
            }
        }
        for (len, want) in [
            (0, "d41d8cd98f00b204e9800998ecf8427e"),
            (1, "0cc175b9c0f1b6a831c399e269772661"),
            (55, "ef1772b6dff9a122358552954ad0df65"),
            (56, "3b0c8ac703f828b04c6c197006d17218"),
            (63, "b06521f39153d618550606be297466d5"),
            (64, "014842d480b571495a4a0363793f7367"),
            (65, "c743a45e0d2e6a95cb859adae0248435"),
            (16383, "5adfef9f07ccc2744571c300a4f9218c"),
            (16384, "09b47cf07c9d0ea589e0e2aa7d0d3550"),
            (16385, "8d075f723556e776f6f5dcf28e6889a7"),
            (1000000, "7707d6ae4e027c70eea2a935c2296f21"),
        ] {
            let input = vec![b'a'; len];
            let got = md5(&input[..]).unwrap();
            assert_eq!(
                got.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                want,
                "length {len}"
            );
            if len < 20000 {
                assert_eq!(md5(Small(std::io::Cursor::new(input))).unwrap(), got)
            }
        }
        assert!(progress(1024 * 1024).contains("/1.0 MiB."));
        assert!(progress(52700).contains("/51.5 KiB."));
        assert!(progress(0).contains("objects."));
    }

    #[test]
    fn explicit_md5_regular_file_forms_only() {
        for args in [
            "hash x",
            "hash -c x",
            "hash -m -c x",
            "hash -m gs://bucket/data",
            "hash -m *.txt",
            "hash -m -",
            "hash -m x y",
            "hash -hm a?b",
            "ls -m a",
        ] {
            let a = args
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            assert!(parse(&a).is_none(), "{args}");
        }
        for args in ["hash -mh x", "hash -h -m x", "-q hash -hm x"] {
            let a = args
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            assert!(parse(&a).unwrap().hex);
        }
    }
}
