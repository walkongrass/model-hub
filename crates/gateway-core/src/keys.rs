use rand::RngCore;
use sha2::{Digest, Sha256};

/// 生成本地 API Key，明文仅在创建时返回，数据库只保存哈希。
pub fn generate_local_key() -> String {
    let mut buf = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut buf);
    format!("sk-lh-{}", hex::encode(buf))
}

pub fn generate_admin_token() -> String {
    let mut buf = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut buf);
    format!("adm-lh-{}", hex::encode(buf))
}

pub fn hash_key(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.trim().as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_format_and_hash() {
        let k = generate_local_key();
        assert!(k.starts_with("sk-lh-"));
        assert_eq!(k.len(), 6 + 32);
        assert_eq!(hash_key(&k), hash_key(&format!(" {} ", k)));
        assert_ne!(hash_key(&k), hash_key(&generate_local_key()));
    }
}
