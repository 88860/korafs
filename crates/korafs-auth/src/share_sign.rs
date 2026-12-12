use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub fn sign_share(token: &str, exp: i64, secret: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(format!("{}:{}", token, exp).as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn verify_share(token: &str, exp: i64, sig: &str, secret: &str) -> bool {
    if exp > 0 && chrono::Utc::now().timestamp() > exp {
        return false;
    }
    let expected = sign_share(token, exp, secret);
    expected.len() == sig.len()
        && expected.bytes().zip(sig.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_signature_verifies_and_rejects_tampering_or_expiry() {
        let secret = "unit_test_hmac_secret_1234567890";
        let future = chrono::Utc::now().timestamp() + 3600;
        let past = chrono::Utc::now().timestamp() - 10;

        let sig = sign_share("tok_abc", future, secret);
        assert!(verify_share("tok_abc", future, &sig, secret));
        assert!(!verify_share("tok_abc", future + 1, &sig, secret));
        assert!(!verify_share("tok_abd", future, &sig, secret));
        assert!(!verify_share("dl:tok_abc", future, &sig, secret));
        assert!(!verify_share("tok_abc", future, &sig, "wrong_secret"));

        let expired_sig = sign_share("tok_abc", past, secret);
        assert!(!verify_share("tok_abc", past, &expired_sig, secret));
    }
}
