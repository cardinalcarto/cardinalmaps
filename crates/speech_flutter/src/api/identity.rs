//! A voice-sharing key has independent 32-byte seeds for each signature.
//! Bind both public keys into both transcripts to prevent key substitution.
use sharing_identity::Identity;

/// Returns (Ed25519 || ML-DSA-65) public keys and signatures, in that order.
pub fn sign_voice_request(seed: Vec<u8>, request: Vec<u8>) -> Result<(Vec<u8>, Vec<u8>), String> {
    let identity = Identity::from_seed(
        seed.as_slice()
            .try_into()
            .map_err(|_| "Invalid voice identity")?,
    );
    let signatures = identity.sign(b"cardinal.place/voice/auth/v1\0", &request);
    Ok((identity.public().to_vec(), signatures))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn matches_worker_vector() {
        let seed = [[1; 32], [2; 32]].concat();
        let request = [b"/api/voices/actions\n".as_slice(), &[0; 24]].concat();
        let (keys, signatures) = sign_voice_request(seed, request).unwrap();
        let digest = Sha256::digest([keys, signatures].concat());
        assert_eq!(
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "b4e8b3dcf719ae8b8943a61d26e2d012a94e88a5cf38b3fcec883178cb094b58"
        );
    }
}
