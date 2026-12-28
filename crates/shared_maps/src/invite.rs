//! Invitation links carry a proof-of-possession seed and a commitment to a
//! nonce only the map members know. Neither membership keys nor map data
//! leave the group. A link only allows asking an editor for access.
use crate::wire::{Applicant, Mode, decode, encode, new_id, random};
use crate::{document::valid_name, valid_hex};
use anyhow::{Result, ensure};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit},
};
use hkdf::Hkdf;
use ml_dsa::{Keypair, MlDsa65, Seed, Signer, SigningKey, Verifier};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sharing_identity::Identity;
use zeroize::Zeroizing;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub issuer: String,
    pub op: String,
    pub mode: Mode,
    pub verifier: String,
    pub nonce: [u8; 32],
}

/// Anyone with the URL can forward a request link. It confers no role.
#[derive(Clone, Serialize, Deserialize)]
pub struct Link {
    pub map: String,
    pub invite: String,
    pub issuer: String,
    pub mode: Mode,
    commitment: [u8; 32],
    seed: [u8; 32],
}

// Before admission there is no shared MLS epoch. The URL fragment and the
// encrypted grant share this secret, while delivery only gets a verifier.
// Bind the preview to the installation and invitation. The signed KeyPackage
// and the link proof cover the complete encrypted extension.
const PROFILE_BYTES: usize = 512;

fn profile_cipher(
    commitment: &[u8],
    map: &str,
    invite: &str,
    applicant: &str,
) -> Result<XChaCha20Poly1305> {
    ensure!(valid_hex(map, 32) && valid_hex(invite, 32) && valid_hex(applicant, 64));
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, commitment)
        .expand_multi_info(
            &[
                b"cardinal.place/maps/request-profile/v1\0",
                map.as_bytes(),
                invite.as_bytes(),
                applicant.as_bytes(),
            ],
            key.as_mut(),
        )
        .map_err(|_| anyhow::anyhow!("invalid request profile key"))?;
    Ok(XChaCha20Poly1305::new((&*key).into()))
}

fn open_profile(commitment: &[u8], map: &str, request: &Applicant, data: &[u8]) -> Result<String> {
    ensure!(data.len() == 24 + PROFILE_BYTES + 16);
    let (nonce, sealed) = data.split_at(24);
    let cipher = profile_cipher(commitment, map, &request.invite, &request.applicant)?;
    let padded = Zeroizing::new(
        cipher
            .decrypt(&XNonce::try_from(nonce)?, sealed)
            .map_err(|_| anyhow::anyhow!("invalid request profile"))?,
    );
    let name = std::str::from_utf8(&padded)?.trim_end_matches('\0');
    ensure!(valid_name(name));
    Ok(name.to_owned())
}

fn proof_message(
    map: &str,
    invite: &str,
    request: &str,
    applicant: &str,
    package: &[u8],
) -> Result<Vec<u8>> {
    ensure!(
        valid_hex(map, 32)
            && valid_hex(invite, 32)
            && valid_hex(request, 32)
            && valid_hex(applicant, 64)
    );
    Ok([
        b"cardinal.place/maps/join/v1\0".as_slice(),
        map.as_bytes(),
        invite.as_bytes(),
        request.as_bytes(),
        applicant.as_bytes(),
        package,
    ]
    .concat())
}

impl Grant {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_hex(&self.issuer, 64)
                && valid_hex(&self.op, 32)
                && decode(&self.verifier)?.len() == 1952
        );
        Ok(())
    }

    pub fn open_profile(&self, map: &str, request: &Applicant, data: &[u8]) -> Result<String> {
        ensure!(self.mode == Mode::Shared);
        open_profile(&Sha256::digest(self.nonce), map, request, data)
    }

    pub fn check(&self, map: &str, request: &Applicant) -> Result<Vec<u8>> {
        let bytes = decode(&request.package)?;
        ensure!(bytes.len() <= 128 * 1024);
        let msg = proof_message(
            map,
            &request.invite,
            &request.request,
            &request.applicant,
            &bytes,
        )?;
        let pk = decode(&self.verifier)?;
        let key = ml_dsa::VerifyingKey::<MlDsa65>::decode(pk.as_slice().try_into()?);
        let proof = ml_dsa::Signature::try_from(decode(&request.proof)?.as_slice())
            .map_err(|_| anyhow::anyhow!("invalid proof"))?;
        ensure!(key.verify(&msg, &proof).is_ok());
        Ok(bytes)
    }
}

impl Link {
    pub fn create(map: &str, issuer: &str, op: &str) -> Result<(Self, Grant)> {
        let nonce = random()?;
        let link = Self::derive(map, &new_id()?, issuer, &nonce)?;
        let grant = Grant {
            issuer: issuer.into(),
            op: op.into(),
            mode: Mode::Shared,
            nonce,
            verifier: link.verifier()?,
        };
        Ok((link, grant))
    }

    // Editors can reconstruct the same URL from the MLS-encrypted nonce.
    // Keep the nonce itself out of the URL. An applicant must be able to
    // verify that the group admitting them already knew its preimage.
    fn derive(map: &str, invite: &str, issuer: &str, nonce: &[u8; 32]) -> Result<Self> {
        let mut seed = [0; 32];
        Hkdf::<Sha256>::new(None, nonce)
            .expand(b"cardinal.place/maps/request-link/v1\0", &mut seed)
            .map_err(|_| anyhow::anyhow!("invalid link seed"))?;
        Ok(Self {
            map: map.into(),
            invite: invite.into(),
            issuer: issuer.into(),
            mode: Mode::Shared,
            commitment: Sha256::digest(nonce).into(),
            seed,
        })
    }

    pub fn from_grant(map: &str, invite: &str, grant: &Grant) -> Result<Self> {
        let link = Self::derive(map, invite, &grant.issuer, &grant.nonce)?;
        ensure!(link.authenticates(grant), "inconsistent link grant");
        Ok(link)
    }

    pub fn parse(fragment: &str) -> Result<Self> {
        ensure!(fragment.len() == 174);
        let b = decode(fragment)?;
        ensure!(b.len() == 130 && b.starts_with(&[1, 0]));
        Ok(Self {
            map: hex::encode(&b[2..18]),
            invite: hex::encode(&b[18..34]),
            issuer: hex::encode(&b[34..66]),
            mode: Mode::Shared,
            commitment: b[66..98].try_into()?,
            seed: b[98..].try_into()?,
        })
    }

    fn context(&self) -> Result<Vec<u8>> {
        let mode = match self.mode {
            Mode::Shared | Mode::Request => 0,
            Mode::Viewer => 1,
            Mode::Admin => 2,
        };
        let mut b = vec![1, mode];
        b.extend(hex::decode(&self.map)?);
        b.extend(hex::decode(&self.invite)?);
        b.extend(hex::decode(&self.issuer)?);
        b.extend_from_slice(&self.commitment);
        Ok(b)
    }

    pub fn fragment(&self) -> Result<String> {
        let mut b = self.context()?;
        b.extend_from_slice(&self.seed);
        Ok(encode(&b))
    }

    fn key(&self) -> Result<SigningKey<MlDsa65>> {
        // Bind everything reviewed before joining to the proof. A rewritten
        // issuer or role must fail at submission, before another member can
        // admit the installation or see its KeyPackage in the request list.
        let mut seed = Zeroizing::new(Seed::default());
        Hkdf::<Sha256>::new(None, &self.seed)
            .expand_multi_info(
                &[b"cardinal.place/maps/link/v1\0", &self.context()?],
                seed.as_mut(),
            )
            .map_err(|_| anyhow::anyhow!("invalid link key"))?;
        Ok(SigningKey::from_seed(&seed))
    }

    fn verifier(&self) -> Result<String> {
        Ok(encode(&self.key()?.verifying_key().encode()))
    }

    pub fn authenticates(&self, grant: &Grant) -> bool {
        self.issuer == grant.issuer
            && self.mode == grant.mode
            && self.verifier().is_ok_and(|v| v == grant.verifier)
            && self.commitment == <[u8; 32]>::from(Sha256::digest(grant.nonce))
    }

    /// Read back the name actually sent, even after a local profile edit.
    pub fn submitted_profile(&self, request: &Applicant) -> Result<Option<String>> {
        if !matches!(self.mode, Mode::Shared | Mode::Request) {
            return Ok(None);
        }
        let package = crate::group::submitted_package(
            &self.map,
            &request.applicant,
            &decode(&request.package)?,
        )?;
        package
            .extensions()
            .unknown(crate::group::REQUEST_PROFILE)
            .map(|preview| open_profile(&self.commitment, &self.map, request, &preview.0))
            .transpose()
    }

    pub fn seal_profile(&self, applicant: &str, name: &str) -> Result<Option<Vec<u8>>> {
        if name.is_empty() {
            return Ok(None);
        }
        ensure!(valid_name(name) && name.len() <= PROFILE_BYTES);
        // Pad even short names to avoid disclosing their length to delivery.
        let mut padded = Zeroizing::new([0u8; PROFILE_BYTES]);
        padded[..name.len()].copy_from_slice(name.as_bytes());
        let cipher = profile_cipher(&self.commitment, &self.map, &self.invite, applicant)?;
        let nonce: XNonce = random::<24>()?.into();
        let sealed = cipher
            .encrypt(&nonce, padded.as_slice())
            .map_err(|_| anyhow::anyhow!("cannot seal request profile"))?;
        Ok(Some([nonce.as_slice(), &sealed].concat()))
    }

    pub fn request(&self, identity: &Identity, package: &[u8]) -> Result<Applicant> {
        let request = new_id()?;
        let applicant = identity.id();
        let msg = proof_message(&self.map, &self.invite, &request, &applicant, package)?;
        let sig = self.key()?.sign(&msg);
        Ok(Applicant {
            invite: self.invite.clone(),
            request,
            applicant,
            package: encode(package),
            proof: encode(&sig.encode()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_belongs_to_one_invitation_and_installation() -> Result<()> {
        let map = new_id()?;
        let identity = Identity::from_seed(&[3; 64]);
        let who = identity.id();
        let (link, grant) = Link::create(&map, &who, &new_id()?)?;
        let link = Link::parse(&link.fragment()?)?;
        let request = link.request(&identity, b"package")?;
        let name = "🐝 Sunny Bee";
        let mut data = link.seal_profile(&who, name)?.unwrap();
        assert_eq!(grant.open_profile(&map, &request, &data)?, name);
        let long = "🐝".repeat(128);
        let other = link.seal_profile(&who, &long)?.unwrap();
        assert_eq!(data.len(), other.len());
        assert_eq!(grant.open_profile(&map, &request, &other)?, long);
        assert!(link.seal_profile(&who, "").unwrap().is_none());
        assert!(link.seal_profile(&who, "invalid\0").is_err());
        assert!(grant.open_profile(&new_id()?, &request, &data).is_err());
        let mut wrong = request.clone();
        wrong.applicant = Identity::from_seed(&[4; 64]).id();
        assert!(grant.open_profile(&map, &wrong, &data).is_err());
        wrong = request.clone();
        wrong.invite = new_id()?;
        assert!(grant.open_profile(&map, &wrong, &data).is_err());
        data[32] ^= 1;
        assert!(grant.open_profile(&map, &request, &data).is_err());
        assert!(grant.open_profile(&map, &request, &data[..10]).is_err());
        for role in [1, 2] {
            let mut bytes = decode(&link.fragment()?)?;
            bytes[1] = role;
            assert!(Link::parse(&encode(&bytes)).is_err());
        }
        Ok(())
    }

    #[test]
    fn fragment_and_proof_are_bound_to_the_approved_key_package() -> Result<()> {
        let map = new_id()?;
        let identity = Identity::from_seed(&[3; 64]);
        let (link, grant) = Link::create(&map, &identity.id(), &new_id()?)?;
        let link = Link::parse(&link.fragment()?)?;
        assert!(link.authenticates(&grant));
        assert_eq!(
            Link::from_grant(&map, &link.invite, &grant)?.fragment()?,
            link.fragment()?
        );
        for index in [2, 18, 34, 66, 98] {
            let mut bytes = decode(&link.fragment()?)?;
            bytes[index] ^= 1;
            let changed = Link::parse(&encode(&bytes))?;
            assert!(!changed.authenticates(&grant));
            let request = changed.request(&identity, b"package")?;
            assert!(grant.check(&changed.map, &request).is_err());
        }
        let mut applicant = link.request(&identity, b"package")?;
        assert_eq!(grant.check(&map, &applicant)?, b"package");
        applicant.package = encode(b"different package");
        assert!(grant.check(&map, &applicant).is_err());
        assert!(Link::parse("bad").is_err());
        Ok(())
    }
}
