//! The voice installation signs both public keys, the exact API path, the
//! time, nonce and JSON. Different request domains cannot be replayed here.
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use ml_dsa::{EncodedVerifyingKey, MlDsa65, Signature, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use sharing_identity::{PUBLIC_LEN, SIGNATURE_LEN, fingerprint, verify};
use sqlx::{PgConnection, PgPool};

use crate::{Error, Result};

const SIGNED_AT: usize = PUBLIC_LEN + SIGNATURE_LEN;
const PAYLOAD: usize = SIGNED_AT + 8 + 16;
const WINDOW_MS: u64 = 300_000;
const AUTH: &[u8] = b"cardinal.place/maps/auth/v1\0";
const JOIN: &[u8] = b"cardinal.place/maps/join/v1\0";
// Outlast the ±5 minute signature window even for a fast client clock.
const REPLAY_SECONDS: i32 = 11 * 60;

pub(crate) struct Signed {
    pub actor: String,
    pub envelope: Bytes,
    // The idempotency check and insert use the same digest. Hash before
    // taking a map lock, particularly for a multi-megabyte snapshot.
    pub digest: [u8; 32],
    // Hash of actor + nonce. The replay cache doesn't need a list of identities.
    nonce: Vec<u8>,
}

impl Signed {
    /// The existing replay-cache key correlates a rejection with exactly
    /// one request without echoing the installation, map, or operation.
    pub fn request_id(&self) -> String {
        hex::encode(&self.nonce)
    }

    pub fn payload(&self) -> &[u8] {
        &self.envelope[PAYLOAD..]
    }

    pub fn verify(path: &str, bytes: Bytes) -> Result<Self> {
        Self::verify_at(path, bytes, now_ms()?)
    }

    fn verify_at(path: &str, bytes: Bytes, now: u64) -> Result<Self> {
        if bytes.len() < PAYLOAD {
            return Err(Error::Unauthenticated);
        }
        let public = &bytes[..PUBLIC_LEN];
        let body = &bytes[SIGNED_AT..];
        let stamp = u64::from_be_bytes(body[..8].try_into().unwrap());
        if now.abs_diff(stamp) > WINDOW_MS {
            return Err(Error::Unauthenticated);
        }

        let signatures = &bytes[PUBLIC_LEN..SIGNED_AT];
        if !verify(
            AUTH,
            public,
            &[path.as_bytes(), b"\n", body].concat(),
            signatures,
        ) {
            return Err(Error::Unauthenticated);
        }
        Ok(Self {
            actor: fingerprint(public),
            digest: Sha256::digest(&bytes[PAYLOAD..]).into(),
            nonce: Sha256::new()
                .chain_update(public)
                .chain_update(&body[8..24])
                .finalize()
                .to_vec(),
            envelope: bytes,
        })
    }

    pub async fn claim(&self, pool: &PgPool) -> Result<()> {
        // Commit the claim independently. Repeating a signed but rejected
        // stale operation after membership changes must never succeed.
        let claim = sqlx::query(
            "INSERT INTO nonces (digest, expires) VALUES ($1, now() + $2 * interval '1 second')
             ON CONFLICT DO NOTHING",
        )
        .bind(&self.nonce)
        .bind(REPLAY_SECONDS)
        .execute(pool)
        .await?;
        if claim.rows_affected() != 1 {
            return Err(Error::Unauthenticated);
        }
        Ok(())
    }
}

/// A cancellation may overtake the original signed POST. Keep a second
/// replay key for that operation through the lifetime of any in-flight
/// signature. Only the same installation's operation can match it.
fn withdrawal(map: &str, actor: &str, op: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"cardinal.place/maps/withdraw/v1\0")
        .chain_update(map)
        .chain_update(actor)
        .chain_update(op)
        .finalize()
        .into()
}

pub(crate) async fn withdraw(
    db: &mut PgConnection,
    map: &str,
    actor: &str,
    op: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO nonces (digest, expires) VALUES ($1, now() + $2 * interval '1 second')
         ON CONFLICT (digest) DO UPDATE SET expires = EXCLUDED.expires",
    )
    .bind(withdrawal(map, actor, op).as_slice())
    .bind(REPLAY_SECONDS)
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn check_withdrawal(
    db: &mut PgConnection,
    map: &str,
    actor: &str,
    op: &str,
) -> Result<()> {
    if sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM nonces WHERE digest = $1)")
        .bind(withdrawal(map, actor, op).as_slice())
        .fetch_one(db)
        .await?
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(crate) fn now_ms() -> Result<u64> {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Unavailable)?;
    time.as_millis().try_into().map_err(|_| Error::Unavailable)
}

pub(crate) fn verify_join(
    verifier: &[u8],
    proof: &[u8],
    map: &str,
    invite: &str,
    request: &str,
    applicant: &str,
    package: &[u8],
) -> Result<()> {
    let message = [
        JOIN,
        map.as_bytes(),
        invite.as_bytes(),
        request.as_bytes(),
        applicant.as_bytes(),
        package,
    ]
    .concat();
    let key = EncodedVerifyingKey::<MlDsa65>::try_from(verifier).map_err(|_| Error::Forbidden)?;
    let sig = Signature::<MlDsa65>::try_from(proof).map_err(|_| Error::Forbidden)?;
    VerifyingKey::<MlDsa65>::decode(&key)
        .verify(&message, &sig)
        .map_err(|_| Error::Forbidden)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sharing_identity::Identity;

    #[test]
    fn maps_match_the_installation_identity_and_have_a_separate_domain() {
        // Independent @noble/curves and @noble/post-quantum vector with the
        // voice fixture's seeds and deterministic ML-DSA signing.
        let mut seed = [1; 64];
        seed[32..].fill(2);
        let identity = Identity::from_seed(&seed);
        let path = "/v1/maps/fetch";
        let stamp = 1_700_000_000_000u64;
        let json = br#"{"map":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","after":42}"#;
        let body = [&stamp.to_be_bytes()[..], &[42; 16], json].concat();
        let request = [path.as_bytes(), b"\n", &body].concat();
        let envelope = |domain| {
            Bytes::from([identity.public(), &identity.sign(domain, &request), &body].concat())
        };
        let bytes = envelope(AUTH);
        assert_eq!(
            hex::encode(Sha256::digest(&bytes)),
            "478ed9c5b4555afd41c21e01ab7d10e7f2ad0b9f5e6609b0bd9c5f8c1564f89b"
        );
        let signed = Signed::verify_at(path, bytes.clone(), stamp + WINDOW_MS).unwrap();
        assert_eq!(
            signed.actor,
            "9aad8f27c2490811bde1cecb81bd9be91220d70c02d6f8c0e0bd19f09f4096fd"
        );
        assert_eq!(signed.payload(), json);
        assert!(Signed::verify_at(path, bytes, stamp + WINDOW_MS + 1).is_err());
        assert!(
            Signed::verify_at(path, envelope(b"cardinal.place/voice/auth/v1\0"), stamp).is_err()
        );
    }
}
