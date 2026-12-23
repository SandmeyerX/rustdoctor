pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub fn stable_id(parts: &[&str]) -> String {
    let mut bytes = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if index != 0 {
            bytes.push(0);
        }
        bytes.extend_from_slice(part.as_bytes());
    }
    format!("{:016x}", fnv1a64(&bytes))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Content version of a documentation source string.
///
/// The hash is computed over the exact UTF-8 bytes of `source` (no trimming or
/// newline normalization) so it always identifies the same bytes used as the
/// final translation map key.
pub fn source_hash(source: &str) -> String {
    format!("sha256:{}", sha256_hex(source.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_hash_matches_sha256_fixed_vectors() {
        assert_eq!(
            source_hash(""),
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            source_hash("abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            source_hash("The password hash output of the PHC string format."),
            "sha256:3f893fc004832904aad61ec07fb1212ab4d222f166480bf912dbcb6a5263f43b"
        );
    }

    #[test]
    fn source_hash_hashes_exact_bytes_without_normalization() {
        let base = source_hash("line\nnext");
        let trailing_space = source_hash("line\nnext ");
        let crlf = source_hash("line\r\nnext");
        let no_final_newline = source_hash("line\nnext");
        let final_newline = source_hash("line\nnext\n");
        let unicode = source_hash("密码哈希输出。");

        assert_ne!(base, trailing_space);
        assert_ne!(base, crlf);
        assert_eq!(base, no_final_newline);
        assert_ne!(base, final_newline);
        assert_ne!(base, unicode);
        assert!(base.starts_with("sha256:"));
        assert_eq!(base.len(), "sha256:".len() + 64);
        assert!(
            base["sha256:".len()..]
                .bytes()
                .all(|byte| { byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) })
        );
    }
}
