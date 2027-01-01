use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha512};

pub fn hash_password(plain: &str) -> Result<String, Box<dyn std::error::Error>> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(plain.as_bytes(), &salt)
        .map_err(|e| e.to_string())?
        .to_string();
    Ok(hash)
}

pub fn verify_password(plain: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else { return false };
    Argon2::default().verify_password(plain.as_bytes(), &parsed).is_ok()
}

/// 常数时间比较（先做 SHA-256 定长摘要再异或，避免泄漏长度）
pub fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    let da = Sha256::digest(a);
    let db = Sha256::digest(b);
    da.iter().zip(db.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// PBKDF2-HMAC-SHA512（单块 64 字节输出，供托管 qBittorrent `Password_PBKDF2` 配置使用）
pub fn pbkdf2_hmac_sha512(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 64] {
    type HmacSha512 = Hmac<Sha512>;
    let mut mac = HmacSha512::new_from_slice(password).expect("HMAC accepts any key size");
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u = mac.finalize().into_bytes();
    let mut out = [0u8; 64];
    out.copy_from_slice(&u);
    for _ in 1..iterations.max(1) {
        let mut mac_iter = HmacSha512::new_from_slice(password).expect("HMAC accepts any key size");
        mac_iter.update(&u);
        u = mac_iter.finalize().into_bytes();
        for (dst, byte) in out.iter_mut().zip(u.iter()) {
            *dst ^= *byte;
        }
    }
    out
}

/// 计算字节切片的 SHA-256 小写十六进制摘要（供下载校验等场景复用）
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
