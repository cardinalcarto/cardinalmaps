//! One restored OpenMLS provider per map. A saved provider includes the
//! one-time KeyPackage before a join, or the complete group and ratchets
//! afterwards. It is persisted in the same encrypted file as the cursor.
use anyhow::{Context, Result, bail, ensure};
use openmls::prelude::tls_codec::{Deserialize as _, Serialize as _};
use openmls::prelude::*;
use openmls::treesync::{LeafNodeSource, errors::LifetimeError};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use sharing_identity::{Identity, PUBLIC_LEN, SIGNATURE_LEN, fingerprint};

const SUITE: Ciphersuite = Ciphersuite::MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44;
const BINDING: &[u8] = b"cardinal.place/maps/credential/v1\0";

/// Inspect only the transport-visible envelope of our own queued messages.
/// OpenMLS leaves the group ID and AAD in the clear, so both must match
/// the intended routing metadata exactly before an upload.
pub(super) fn check_outgoing(map: &str, aad: &[u8], bytes: &[u8], commit: bool) -> Result<()> {
    let MlsMessageBodyIn::PrivateMessage(message) =
        MlsMessageIn::tls_deserialize_exact(bytes)?.extract()
    else {
        bail!("expected a private MLS message")
    };
    ensure!(message.group_id().as_slice() == map.as_bytes() && message.aad() == aad);
    let expected = if commit {
        ContentType::Commit
    } else {
        ContentType::Application
    };
    ensure!(message.content_type() == expected);
    Ok(())
}

fn decode_welcome(bytes: &[u8]) -> Result<Welcome> {
    let MlsMessageBodyIn::Welcome(welcome) = MlsMessageIn::tls_deserialize_exact(bytes)?.extract()
    else {
        bail!("expected MLS Welcome")
    };
    ensure!(welcome.ciphersuite() == SUITE);
    Ok(welcome)
}

pub(super) fn check_welcome(bytes: &[u8]) -> Result<()> {
    decode_welcome(bytes).map(drop)
}

// KeyPackage expiry limits when an editor can admit somebody, not how
// long that person remains a member. An authenticated tree or log can
// include leaves from different, non-overlapping validity periods. Still
// reject future, empty, inverted and overlong periods when reading history.
fn check_recorded_lifetime(lifetime: &Lifetime) -> Result<()> {
    ensure!(lifetime.not_before() < lifetime.not_after() && lifetime.has_acceptable_range());
    match lifetime.validate() {
        Ok(()) | Err(LifetimeError::Expired { .. }) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Saved {
    public: Vec<u8>,
    entries: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Saved {
    fn capture(provider: &OpenMlsRustCrypto, signer: &SignatureKeyPair) -> Result<Self> {
        let entries = provider
            .storage()
            .values
            .read()
            .map_err(|_| anyhow::anyhow!("MLS storage unavailable"))?
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Ok(Self {
            public: signer.to_public_vec(),
            entries,
        })
    }

    fn restore(&self) -> Result<(OpenMlsRustCrypto, SignatureKeyPair)> {
        let provider = OpenMlsRustCrypto::default();
        provider
            .storage()
            .values
            .write()
            .map_err(|_| anyhow::anyhow!("MLS storage unavailable"))?
            .extend(self.entries.iter().cloned());
        let signer = SignatureKeyPair::read(
            provider.storage(),
            &self.public,
            SUITE.signature_algorithm(),
        )
        .context("missing MLS signature key")?;
        Ok((provider, signer))
    }

    pub fn open(&self, map: &str) -> Result<Session> {
        let (provider, signer) = self.restore()?;
        let group = MlsGroup::load(provider.storage(), &GroupId::from_slice(map.as_bytes()))?
            .context("missing MLS group")?;
        ensure!(group.ciphersuite() == SUITE);
        Ok(Session {
            provider,
            signer,
            group,
        })
    }

    pub fn join(&self, map: &str, welcome: &[u8]) -> Result<Session> {
        let (provider, signer) = self.restore()?;
        let welcome = decode_welcome(welcome)?;
        let config = MlsGroupJoinConfig::builder()
            .use_ratchet_tree_extension(true)
            .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
            .build();
        let group = StagedWelcome::build_from_welcome(&provider, &config, welcome)?
            .skip_lifetime_validation()
            .build()?
            .into_group(&provider)?;
        ensure!(group.group_id().as_slice() == map.as_bytes() && group.ciphersuite() == SUITE);
        for leaf in group.export_ratchet_tree().leaves() {
            if let LeafNodeSource::KeyPackage(lifetime) = leaf.leaf_node_source() {
                check_recorded_lifetime(lifetime)?;
            }
        }
        Ok(Session {
            provider,
            signer,
            group,
        })
    }
}

pub struct Session {
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    group: MlsGroup,
}

fn capabilities() -> Capabilities {
    Capabilities::new(
        None,
        Some(&[SUITE]),
        None,
        None,
        Some(&[CredentialType::Basic]),
    )
}

// MLS signs with a fresh key for this map. An installation must prove that it
// owns this key binding. A claimed fingerprint or display name isn't enough.
fn keys(
    map: &str,
    identity: &Identity,
) -> Result<(OpenMlsRustCrypto, SignatureKeyPair, CredentialWithKey)> {
    ensure!(map.len() == 32);
    let provider = OpenMlsRustCrypto::default();
    provider.crypto().supports(SUITE)?;
    let signer = SignatureKeyPair::new(SUITE.signature_algorithm())?;
    signer.store(provider.storage())?;
    let proof = identity.sign(BINDING, &[map.as_bytes(), signer.public()].concat());
    let credential = BasicCredential::new([identity.public(), &proof].concat());
    let credential = CredentialWithKey {
        credential: credential.into(),
        signature_key: signer.to_public_vec().into(),
    };
    Ok((provider, signer, credential))
}

fn id(credential: &Credential) -> Result<String> {
    let bytes = credential.serialized_content();
    ensure!(
        credential.credential_type() == CredentialType::Basic
            && bytes.len() == PUBLIC_LEN + SIGNATURE_LEN
    );
    Ok(fingerprint(&bytes[..PUBLIC_LEN]))
}

fn verified(map: &str, credential: &Credential, key: &[u8]) -> Result<String> {
    let who = id(credential)?;
    let (public, sig) = credential.serialized_content().split_at(PUBLIC_LEN);
    ensure!(sharing_identity::verify(
        BINDING,
        public,
        &[map.as_bytes(), key].concat(),
        sig
    ));
    Ok(who)
}

// Private-use KeyPackage extension. The encrypted preview is never included
// in the LeafNode or required of other members.
pub(super) const REQUEST_PROFILE: u16 = 0xff01;

pub fn key_package(
    map: &str,
    identity: &Identity,
    preview: Option<Vec<u8>>,
) -> Result<(Saved, Vec<u8>)> {
    key_package_with_lifetime(map, identity, Lifetime::default(), preview)
}

pub(super) fn key_package_with_lifetime(
    map: &str,
    identity: &Identity,
    lifetime: Lifetime,
    preview: Option<Vec<u8>>,
) -> Result<(Saved, Vec<u8>)> {
    let (provider, signer, credential) = keys(map, identity)?;
    let mut builder = KeyPackage::builder()
        .key_package_lifetime(lifetime)
        .leaf_node_capabilities(capabilities());
    if let Some(data) = preview {
        builder = builder
            .capabilities_policy(CapabilitiesPolicy::Widen)
            .key_package_extensions(Extensions::single(Extension::Unknown(
                REQUEST_PROFILE,
                UnknownExtension(data),
            ))?);
    }
    let package = builder.build(SUITE, &provider, &signer, credential)?;
    Ok((
        Saved::capture(&provider, &signer)?,
        package.key_package().tls_serialize_detached()?,
    ))
}

pub fn validate_package(map: &str, target: &str, bytes: &[u8]) -> Result<KeyPackage> {
    package_with_policy(map, target, bytes, LeafNodeLifetimePolicy::Verify)
}

/// Only for displaying our own saved request. Never use an archived
/// package for a new admission.
pub(super) fn submitted_package(map: &str, target: &str, bytes: &[u8]) -> Result<KeyPackage> {
    let package = package_with_policy(map, target, bytes, LeafNodeLifetimePolicy::Skip)?;
    check_recorded_lifetime(package.life_time())?;
    Ok(package)
}

fn package_with_policy(
    map: &str,
    target: &str,
    bytes: &[u8],
    policy: LeafNodeLifetimePolicy,
) -> Result<KeyPackage> {
    ensure!(bytes.len() <= 128 * 1024);
    let package = KeyPackageIn::tls_deserialize_exact(bytes)?.validate_with_lifetime_policy(
        OpenMlsRustCrypto::default().crypto(),
        ProtocolVersion::Mls10,
        policy,
    )?;
    ensure!(package.ciphersuite() == SUITE && package.life_time().has_acceptable_range());
    let leaf = package.leaf_node();
    let caps = leaf.capabilities();
    ensure!(
        caps.versions().contains(&ProtocolVersion::Mls10)
            && caps.ciphersuites().contains(&SUITE.into())
            && caps.credentials().contains(&CredentialType::Basic)
    );
    ensure!(verified(map, leaf.credential(), leaf.signature_key().as_slice())? == target);
    Ok(package)
}

impl Session {
    pub fn create(map: &str, identity: &Identity) -> Result<Self> {
        let (provider, signer, credential) = keys(map, identity)?;
        let config = MlsGroupCreateConfig::builder()
            .use_ratchet_tree_extension(true)
            .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
            .capabilities(capabilities())
            .ciphersuite(SUITE)
            .build();
        let group = MlsGroup::new_with_group_id(
            &provider,
            &signer,
            &config,
            GroupId::from_slice(map.as_bytes()),
            credential,
        )?;
        Ok(Self {
            provider,
            signer,
            group,
        })
    }

    pub fn save(&self) -> Result<Saved> {
        Saved::capture(&self.provider, &self.signer)
    }

    pub fn verify_roster(&self, map: &str, expected: impl Iterator<Item = String>) -> Result<()> {
        let mut roster = expected.collect::<std::collections::BTreeSet<_>>();
        for member in self.group.members() {
            let who = verified(map, &member.credential, &member.signature_key)?;
            ensure!(roster.remove(&who), "unexpected or duplicate MLS member");
        }
        ensure!(roster.is_empty(), "missing MLS member");
        Ok(())
    }

    pub fn send(&mut self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        self.group.set_aad(aad.to_vec());
        Ok(self
            .group
            .create_message(&self.provider, &self.signer, plaintext)?
            .to_bytes()?)
    }

    fn receive(
        &mut self,
        sender: &str,
        aad: &[u8],
        bytes: &[u8],
        lifetime_policy: LeafNodeLifetimePolicy,
    ) -> Result<ProcessedMessageContent> {
        let msg = MlsMessageIn::tls_deserialize_exact(bytes)?.try_into_protocol_message()?;
        ensure!(
            msg.wire_format() == WireFormat::PrivateMessage && msg.epoch() == self.group.epoch()
        );
        let processed = self.group.process_message_with_lifetime_policy(
            &self.provider,
            msg,
            lifetime_policy,
        )?;
        ensure!(matches!(processed.sender(), Sender::Member(_)));
        ensure!(
            id(processed.credential())? == sender && processed.aad() == aad,
            "incorrect MLS envelope"
        );
        Ok(processed.into_content())
    }

    pub fn read(&mut self, sender: &str, aad: &[u8], bytes: &[u8]) -> Result<Vec<u8>> {
        match self.receive(sender, aad, bytes, LeafNodeLifetimePolicy::Verify)? {
            ProcessedMessageContent::ApplicationMessage(m) => Ok(m.into_bytes()),
            _ => bail!("expected MLS application data"),
        }
    }

    fn index(&self, target: &str) -> Result<LeafNodeIndex> {
        self.group
            .members()
            .find_map(|m| (id(&m.credential).ok().as_deref() == Some(target)).then_some(m.index))
            .context("missing MLS member")
    }

    /// Return the state to use on a rejected commit. The handshake ratchet
    /// has advanced. Only the candidate instance enters the next epoch.
    fn stage(&mut self) -> Result<Saved> {
        let staged = self.save()?;
        let map = std::str::from_utf8(self.group.group_id().as_slice())?;
        let mut old = staged.open(map)?;
        old.group.clear_pending_commit(old.provider.storage())?;
        self.group.merge_pending_commit(&self.provider)?;
        old.save()
    }

    pub fn admit(&mut self, aad: &[u8], package: KeyPackage) -> Result<(Saved, Vec<u8>, Vec<u8>)> {
        // Approval can happen much later than the initial request review.
        package.life_time().validate()?;
        ensure!(package.life_time().has_acceptable_range());
        self.group.set_aad(aad.to_vec());
        let (commit, welcome, _) =
            self.group
                .add_members(&self.provider, &self.signer, &[package])?;
        Ok((self.stage()?, commit.to_bytes()?, welcome.to_bytes()?))
    }

    pub fn remove(&mut self, aad: &[u8], target: &str) -> Result<(Saved, Vec<u8>)> {
        let leaf = self.index(target)?;
        self.group.set_aad(aad.to_vec());
        let (commit, _, _) = self
            .group
            .remove_members(&self.provider, &self.signer, &[leaf])?;
        Ok((self.stage()?, commit.to_bytes()?))
    }

    pub fn commit(
        &mut self,
        sender: &str,
        aad: &[u8],
        bytes: &[u8],
        target: &str,
        adding: bool,
    ) -> Result<()> {
        // These are committed log entries, not pending requests. Check
        // the signed Add's historical lifetime below before merging it.
        let policy = if adding {
            LeafNodeLifetimePolicy::Skip
        } else {
            LeafNodeLifetimePolicy::Verify
        };
        let ProcessedMessageContent::StagedCommitMessage(staged) =
            self.receive(sender, aad, bytes, policy)?
        else {
            bail!("expected MLS Commit")
        };
        ensure!(staged.queued_proposals().count() == 1);
        if adding {
            let add = staged.add_proposals().next().context("expected Add")?;
            let package = add.add_proposal().key_package();
            check_recorded_lifetime(package.life_time())?;
            ensure!(id(package.leaf_node().credential())? == target);
        } else {
            let remove = staged
                .remove_proposals()
                .next()
                .context("expected Remove")?;
            ensure!(remove.remove_proposal().removed() == self.index(target)?);
        }
        self.group.merge_staged_commit(&self.provider, *staged)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installation_bound_mls_key_signs_the_encrypted_preview() -> Result<()> {
        let map = "d".repeat(32);
        let identity = Identity::from_seed(&[7; 64]);
        let data = vec![0x42; 64];
        let (_, mut encoded) = key_package(&map, &identity, Some(data.clone()))?;
        let package = validate_package(&map, &identity.id(), &encoded)?;
        assert_eq!(
            package.extensions().unknown(REQUEST_PROFILE).unwrap().0,
            data
        );
        assert!(
            package
                .leaf_node()
                .extensions()
                .unknown(REQUEST_PROFILE)
                .is_none()
        );
        let offset = encoded.windows(data.len()).position(|w| w == data).unwrap();
        encoded[offset] ^= 1;
        assert!(validate_package(&map, &identity.id(), &encoded).is_err());
        Ok(())
    }

    #[test]
    fn recorded_lifetimes_must_be_bounded_and_have_started() {
        for invalid in [
            Lifetime::init(1000, 1000),
            Lifetime::init(2000, 1000),
            Lifetime::init(0, u64::MAX),
            Lifetime::init(u64::MAX - 10, u64::MAX),
        ] {
            assert!(check_recorded_lifetime(&invalid).is_err());
        }
    }

    #[test]
    fn admission_outlives_its_key_package() -> Result<()> {
        let map = "a".repeat(32);
        let alice = Identity::from_seed(&[1; 64]);
        let bob = Identity::from_seed(&[2; 64]);
        let carol = Identity::from_seed(&[3; 64]);
        let dana = Identity::from_seed(&[4; 64]);
        let mut a = Session::create(&map, &alice)?;
        let (pending, kp) = key_package(&map, &bob, None)?;
        let (_, _, welcome) = a.admit(b"join", validate_package(&map, &bob.id(), &kp)?)?;
        let mut b = pending.join(&map, &welcome)?;

        // Build a real Add as of a time when Carol's request was valid.
        // It is now too old to approve again, but Bob must be able to
        // catch up and Dana must be able to join the resulting group.
        let (_, kp) = key_package_with_lifetime(&map, &carol, Lifetime::init(1000, 2000), None)?;
        assert!(validate_package(&map, &carol.id(), &kp).is_err());
        let archived = submitted_package(&map, &carol.id(), &kp)?;
        assert!(a.admit(b"expired", archived).is_err());
        let then = LeafNodeLifetimePolicy::VerifyAt(1500);
        let package = KeyPackageIn::tls_deserialize_exact(&kp)?.validate_with_lifetime_policy(
            a.provider.crypto(),
            ProtocolVersion::Mls10,
            then,
        )?;
        a.group.set_aad(b"history".to_vec());
        let bundle = a
            .group
            .commit_builder()
            .propose_adds([package])
            .leaf_node_lifetime_policy(then)
            .load_psks(a.provider.storage())?
            .build(a.provider.rand(), a.provider.crypto(), &a.signer, |_| true)?
            .stage_commit(&a.provider)?;
        a.group.merge_pending_commit(&a.provider)?;
        let (commit, _, _) = bundle.into_messages();
        b.commit(
            &alice.id(),
            b"history",
            &commit.to_bytes()?,
            &carol.id(),
            true,
        )?;

        let (pending, kp) = key_package(&map, &dana, None)?;
        let (_, _, welcome) = a.admit(b"join", validate_package(&map, &dana.id(), &kp)?)?;
        let mut d = pending.join(&map, &welcome)?;
        d.verify_roster(
            &map,
            [alice.id(), bob.id(), carol.id(), dana.id()].into_iter(),
        )?;
        let msg = a.send(b"edit", b"hello")?;
        assert_eq!(d.read(&alice.id(), b"edit", &msg)?, b"hello");
        Ok(())
    }

    #[test]
    fn persisted_pq_group_invites_commits_and_removal() -> Result<()> {
        let map = "a".repeat(32);
        let alice = Identity::from_seed(&[1; 64]);
        let bob = Identity::from_seed(&[2; 64]);
        let carol = Identity::from_seed(&[3; 64]);
        let mut a = Session::create(&map, &alice)?;
        let (pending, kp) = key_package(&map, &bob, None)?;
        assert!(validate_package(&map, &carol.id(), &kp).is_err());
        assert!(validate_package(&"b".repeat(32), &bob.id(), &kp).is_err());
        let package = validate_package(&map, &bob.id(), &kp)?;
        let (old, _, welcome) = a.admit(b"join", package)?;
        old.open(&map)?
            .verify_roster(&map, [alice.id()].into_iter())?;
        let mut b = pending.join(&map, &welcome)?;
        b.verify_roster(&map, [alice.id(), bob.id()].into_iter())?;
        let msg = b.send(b"edit", b"sensitive location")?;
        assert!(!msg.windows(18).any(|v| v == b"sensitive location"));
        let saved = a.save()?;
        assert!(saved.open(&map)?.read(&carol.id(), b"edit", &msg).is_err());
        assert!(saved.open(&map)?.read(&bob.id(), b"profile", &msg).is_err());
        let mut a = saved.open(&map)?;
        assert_eq!(a.read(&bob.id(), b"edit", &msg)?, b"sensitive location");
        assert!(a.read(&bob.id(), b"edit", &msg).is_err());
        let (pending, kp) = key_package(&map, &carol, None)?;
        let (_, commit, welcome) = b.admit(b"join", validate_package(&map, &carol.id(), &kp)?)?;
        a.commit(&bob.id(), b"join", &commit, &carol.id(), true)?;
        let mut c = pending.join(&map, &welcome)?;
        let (_, commit) = a.remove(b"remove", &bob.id())?;
        c.commit(&alice.id(), b"remove", &commit, &bob.id(), false)?;
        let msg = a.send(b"edit", b"after removal")?;
        assert!(b.read(&alice.id(), b"edit", &msg).is_err());
        assert_eq!(c.read(&alice.id(), b"edit", &msg)?, b"after removal");
        Ok(())
    }
}
