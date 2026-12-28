//! Installation identity. Preserve the original voice key file, key ordering and
//! publisher ID so blocking follows an installation across sharing features.
#![forbid(unsafe_code)]

use ed25519_dalek::{SigningKey as EdKey, VerifyingKey as EdPublic};
use ml_dsa::{Keypair, MlDsa65, Seed, Signer, SigningKey, Verifier};
use sha2::{Digest, Sha256};

pub const PUBLIC_LEN: usize = 32 + 1952;
pub const SIGNATURE_LEN: usize = 64 + 3309;

pub struct Identity {
    ed: EdKey,
    ml: SigningKey<MlDsa65>,
    public: Vec<u8>,
}

impl Identity {
    pub fn from_seed(seed: &[u8; 64]) -> Self {
        let ed = EdKey::from_bytes(seed[..32].try_into().unwrap());
        let ml = SigningKey::<MlDsa65>::from_seed(&Seed::try_from(&seed[32..]).unwrap());
        let mut public = ed.verifying_key().to_bytes().to_vec();
        public.extend_from_slice(&ml.verifying_key().encode());
        Self { ed, ml, public }
    }

    pub fn public(&self) -> &[u8] {
        &self.public
    }

    pub fn id(&self) -> String {
        fingerprint(&self.public)
    }

    /// Bind both public keys into both signatures. The domain is selected by
    /// the calling protocol, never taken from the signed data.
    pub fn sign(&self, domain: &'static [u8], request: &[u8]) -> Vec<u8> {
        let message = [domain, &self.public, request].concat();
        let mut signatures = self.ed.sign(&message).to_bytes().to_vec();
        signatures.extend_from_slice(&self.ml.sign(&message).encode());
        signatures
    }
}

pub fn fingerprint(public: &[u8]) -> String {
    hex::encode(Sha256::digest(public))
}

pub fn verify(domain: &'static [u8], public: &[u8], request: &[u8], signatures: &[u8]) -> bool {
    if public.len() != PUBLIC_LEN || signatures.len() != SIGNATURE_LEN {
        return false;
    }
    let Ok(ed) = EdPublic::from_bytes(public[..32].try_into().unwrap()) else {
        return false;
    };
    let message = [domain, public, request].concat();
    let ed_sig = ed25519_dalek::Signature::from_bytes(signatures[..64].try_into().unwrap());
    if ed.verify_strict(&message, &ed_sig).is_err() {
        return false;
    }
    let ml = ml_dsa::VerifyingKey::<MlDsa65>::decode((&public[32..]).try_into().unwrap());
    let Ok(ml_sig) = ml_dsa::Signature::<MlDsa65>::try_from(&signatures[64..]) else {
        return false;
    };
    ml.verify(&message, &ml_sig).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_keys_and_signatures_are_bound() {
        let identity = Identity::from_seed(&[1; 64]);
        let mut sig = identity.sign(b"test\0", b"request");
        let pk = identity.public();
        assert!(verify(b"test\0", pk, b"request", &sig));
        assert!(!verify(b"other\0", pk, b"request", &sig));
        assert!(!verify(b"test\0", pk, b"other", &sig));
        for i in [0, 64] {
            sig[i] ^= 1;
            assert!(!verify(b"test\0", pk, b"request", &sig));
            sig[i] ^= 1;
        }
    }
}
