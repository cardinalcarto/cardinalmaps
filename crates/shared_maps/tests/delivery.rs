//! Run against a disposable delivery service on loopback. The fixture only
//! needs PostgreSQL. All messages use the actual public mobile-client API.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use openmls::prelude::{MlsMessageBodyIn, MlsMessageIn, WireFormat, tls_codec::Deserialize as _};
use serde_json::{Value, json};
use shared_maps::{Client, Request};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};
use tempfile::TempDir;

const TITLE: &str = "Cardinal's secret bookshops";
const DISPLAY: &str = "Private display name";
const NOTE: &str = "Very private note about coffee";
const SIGNED_HEADER: usize =
    sharing_identity::PUBLIC_LEN + sharing_identity::SIGNATURE_LEN + 8 + 16;

fn check_private(bytes: &[u8]) {
    for secret in [
        TITLE,
        DISPLAY,
        NOTE,
        "42.41672130371346",
        "-122.32133412200525",
        "Private regional bookshops",
        "poi:9871234",
    ] {
        assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
    }
}

fn send(request: &Request) -> Result<(u16, Vec<u8>)> {
    check_private(&request.bytes);
    let fields: Value = serde_json::from_slice(&request.bytes[SIGNED_HEADER..])?;
    // An encoded plaintext would pass a search on the outer JSON. Inspect
    // the real binary parts too, including membership Commits and snapshots.
    for key in [
        "body", "snapshot", "welcome", "package", "proof", "verifier",
    ] {
        let Some(encoded) = fields.get(key) else {
            continue;
        };
        let bytes = URL_SAFE_NO_PAD.decode(encoded.as_str().context("non-binary field")?)?;
        check_private(&bytes);
        match key {
            "body" | "snapshot" => {
                let message = MlsMessageIn::tls_deserialize_exact(&bytes)?;
                assert_eq!(message.wire_format(), WireFormat::PrivateMessage);
            }
            "welcome" => {
                let MlsMessageBodyIn::Welcome(welcome) =
                    MlsMessageIn::tls_deserialize_exact(&bytes)?.extract()
                else {
                    anyhow::bail!("invalid Welcome");
                };
                assert_eq!(welcome.ciphersuite(), openmls::prelude::Ciphersuite::MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44);
            }
            _ => {}
        }
    }
    if request.path == "/v1/maps/report" && fields.get("submission").is_some() {
        assert!(fields["map"].is_string() && fields["reason"].is_string());
        assert_eq!(fields["submission"].as_str().unwrap().len(), 32);
        assert_eq!(
            fields.as_object().unwrap().len(),
            if fields.get("details").is_some() {
                4
            } else {
                3
            }
        );
        assert!(fields.get("op").is_none());
    } else if request.path == "/v1/maps/report" {
        assert_eq!(fields.as_object().unwrap().len(), 3);
        for name in ["map", "op", "reason"] {
            assert!(fields[name].is_string());
        }
    }
    transmit(request)
}

fn transmit(request: &Request) -> Result<(u16, Vec<u8>)> {
    let addr: SocketAddr = std::env::var("CARDINAL_DELIVERY_TEST_ADDR")?.parse()?;
    ensure!(addr.ip().is_loopback());
    let mut io = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    io.set_read_timeout(Some(Duration::from_secs(10)))?;
    let path = &request.path;
    write!(
        io,
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        request.bytes.len()
    )?;
    io.write_all(&request.bytes)?;
    let mut response = vec![];
    io.read_to_end(&mut response)?;
    let i = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("no response")?;
    let header = std::str::from_utf8(&response[..i])?;
    let status = header
        .split_whitespace()
        .nth(1)
        .context("no status")?
        .parse()?;
    let data = response[i + 4..].to_vec();
    assert!(
        header
            .to_ascii_lowercase()
            .contains(&format!("content-length: {}", data.len()))
    );
    Ok((status, data))
}

struct Phone {
    dir: TempDir,
    seed: [u8; 64],
    app: Client,
    map: String,
}

impl Phone {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let mut seed = [0; 64];
        getrandom::fill(&mut seed).unwrap();
        let app = Client::open(dir.path(), &seed)?;
        Ok(Self {
            dir,
            seed,
            app,
            map: String::new(),
        })
    }
    fn restart(&mut self) -> Result<()> {
        self.app = Client::open(self.dir.path(), &self.seed)?;
        Ok(())
    }
    fn id(&self) -> String {
        self.app.installation().into()
    }
    fn act(&mut self, action: Value) -> Result<String> {
        self.app.act(&self.map, serde_json::from_value(action)?)
    }
    fn view(&self) -> Value {
        self.app.view(&self.map).unwrap()
    }
    fn sync(&mut self) -> Result<()> {
        let start = self.app.begin(&self.map)?;
        self.finish(start)
    }
    // Exercise the mobile receive boundary in isolation. A rejected reply
    // must not advance the cursor, ratchets or published projection.
    fn reject_reply(&mut self, path: &str, reply: &Value) -> Result<()> {
        let before = self.view();
        assert_eq!(self.app.begin(&self.map)?.unwrap().path, path);
        let bytes = serde_json::to_vec(reply)?;
        assert!(self.app.receive(&self.map, 200, &bytes).is_err());
        self.restart()?;
        assert_eq!(self.view(), before);
        Ok(())
    }
    fn finish(&mut self, mut next: Option<Request>) -> Result<()> {
        for _ in 0..100 {
            let Some(req) = next else { return Ok(()) };
            let (status, body) = send(&req)?;
            next = self
                .app
                .receive(&self.map, status, &body)
                .with_context(|| format!("{} {status}", req.path))?;
        }
        anyhow::bail!("sync loop")
    }
    fn staged(&mut self) -> Result<Request> {
        let first = self.app.begin(&self.map)?.unwrap();
        let (code, bytes) = send(&first)?;
        let second = self.app.receive(&self.map, code, &bytes)?.unwrap();
        assert_eq!(second.path, "/v1/maps/append");
        Ok(second)
    }
    fn create(&mut self) -> Result<()> {
        self.map = self.act(json!({"action":"create","title":TITLE,"name":DISPLAY}))?;
        self.sync()
    }
    fn invite(&mut self) -> Result<(String, String)> {
        let id = self.act(json!({"action":"invite"}))?;
        assert_eq!(self.act(json!({"action":"invite"}))?, id);
        if self.view()["link"]["pending"] == true {
            assert!(self.app.fragment(&self.map, &id).is_err());
        }
        self.sync()?;
        let current = self.view()["link"]["id"].as_str().unwrap().to_owned();
        Ok((current.clone(), self.app.fragment(&self.map, &current)?))
    }
    fn reset(&mut self) -> Result<(String, String)> {
        let old = self.view()["link"]["id"].clone();
        self.act(json!({"action":"reset_link","invite":old}))?;
        self.invite()
    }
    fn approve(&mut self, person: &Phone, role: &str) -> Result<()> {
        self.sync()?;
        let request = person.view()["request"].clone();
        assert_eq!(person.view()["state"], "joining");
        self.act(json!({"action":"approve","request":request,"role":role}))?;
        self.sync()
    }
    fn join(&mut self, fragment: &str) -> Result<()> {
        self.map = self.act(json!({"action":"join","fragment":fragment,"name":DISPLAY}))?;
        self.sync()
    }
}

fn add(id: &str) -> Value {
    json!({"action":"add","place":{"id":id,"lat":42.41672130371346,"lon":-122.32133412200525,"name":id,"note":NOTE,"emoji":"📚"}})
}

fn editors() -> Result<(Phone, Phone)> {
    let (mut alice, mut bob) = (Phone::new()?, Phone::new()?);
    alice.create()?;
    let (_, link) = alice.invite()?;
    bob.join(&link)?;
    alice.approve(&bob, "admin")?;
    bob.sync()?;
    alice.sync()?;
    assert_eq!(bob.view()["role"], "admin");
    Ok((alice, bob))
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn throttled_edits_keep_their_ciphertext_and_only_sync_once() -> Result<()> {
    let (mut owner, mut editor) = editors()?;
    let list = owner.act(json!({"action":"create_list","name":"Private regional bookshops"}))?;
    let mut place = add("poi:9871234");
    place["list"] = json!(list);
    owner.act(place)?;
    let staged = owner.staged()?;
    let before = owner.view();
    for status in [429, 503] {
        assert!(owner.app.receive(&owner.map, status, &[]).is_err());
        owner.restart()?;
        assert_eq!(owner.view(), before);
        let retry = owner.app.begin(&owner.map)?.unwrap();
        assert_eq!(retry.path, staged.path);
        assert_eq!(retry.bytes[SIGNED_HEADER..], staged.bytes[SIGNED_HEADER..]);
        assert_ne!(retry.bytes, staged.bytes);
    }
    owner.sync()?;
    editor.sync()?;
    assert_eq!(editor.view()["places"], owner.view()["places"]);
    assert_eq!(editor.view()["places"].as_array().unwrap().len(), 1);
    assert_eq!(owner.view()["pending"], 0);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn local_layers_follow_remote_additions_in_order_and_survive_offline_work() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let list = alice.act(json!({"action":"create_list","name":"Hikes"}))?;
    let add_to_list = |id| {
        let mut action = add(id);
        action["list"] = json!(list);
        action
    };
    alice.act(add_to_list("A"))?;
    alice.act(add_to_list("B"))?;
    alice.sync()?;
    bob.sync()?;
    bob.act(json!({"action":"visible","list":list,"place":"A","show":true}))?;
    bob.restart()?;
    assert_eq!(bob.view()["visible"], Value::Null);
    assert_eq!(bob.view()["pending"], 0);

    // A single pull first sees a mixed list, then an all-on list. Each new
    // place should inherit exactly what it would with a sync after every edit.
    alice.act(add_to_list("C"))?;
    alice.sync()?;
    bob.sync()?;
    let visible = |phone: &Phone, id: &str| {
        phone.view()["places"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["value"]["id"] == id)
            .unwrap()["visible"]
            .as_bool()
            .unwrap()
    };
    assert!(!visible(&bob, "C"));
    for id in ["B", "C"] {
        alice.act(json!({"action":"delete","id":id,"list":list}))?;
    }
    alice.act(add_to_list("D"))?;
    alice.sync()?;
    bob.sync()?;
    assert!(visible(&bob, "D"));
    assert_eq!(bob.view()["visible"], true);
    assert_eq!(alice.view()["visible"], false);

    // Include a local hidden copy that the inbound log doesn't know about.
    bob.act(add_to_list("E"))?;
    bob.act(json!({"action":"visible","list":list,"place":"E","show":false}))?;
    alice.act(add_to_list("F"))?;
    alice.sync()?;
    bob.sync()?;
    bob.restart()?;
    assert!(visible(&bob, "A"));
    assert!(!visible(&bob, "E"));
    assert!(!visible(&bob, "F"));
    assert_eq!(bob.view()["lists"][0]["visible"], Value::Null);
    alice.sync()?;
    assert_eq!(alice.view()["visible"], false);

    // A queued local edit shouldn't cause the client to treat a whole
    // batch of remote edits as one addition to a mixed list.
    bob.act(json!({"action":"rename_list","id":list,"name":"Day hikes"}))?;
    let mut charlie = Phone::new()?;
    let (_, link) = alice.invite()?;
    charlie.join(&link)?;
    alice.approve(&charlie, "viewer")?;
    for id in ["E", "F"] {
        alice.act(json!({"action":"delete","id":id,"list":list}))?;
    }
    alice.act(add_to_list("G"))?;
    alice.sync()?;
    bob.sync()?;
    assert!(visible(&bob, "G"));
    assert_eq!(bob.view()["lists"][0]["title"]["value"], "Day hikes");
    charlie.sync()?;
    assert_eq!(charlie.view()["visible"], false);
    assert!(!visible(&charlie, "G"));
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn whole_map_reports_survive_restarts_without_attaching_group_content() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let details = "They repeatedly invited strangers.\nPlease review.";
    assert!(
        bob.act(json!({"action":"report_map","reason":"consent","details":"x".repeat(4097)}))
            .is_err()
    );
    assert!(
        bob.act(json!({"action":"report_map","reason":"consent","op":"1".repeat(32)}))
            .is_err()
    );
    bob.act(json!({"action":"report_map","reason":"other","details":details}))?;
    bob.act(json!({"action":"report_map","reason":"consent"}))?;
    assert!(!bob.view().to_string().contains(details));
    bob.restart()?;
    alice.act(json!({"action":"remove","target":bob.id()}))?;
    alice.sync()?;
    let fetch = bob.app.begin(&bob.map)?.unwrap();
    let (code, reply) = send(&fetch)?;
    assert_eq!(code, 410);
    let report = bob.app.receive(&bob.map, code, &reply)?.unwrap();
    assert_eq!(report.path, "/v1/maps/report");
    let fields: Value = serde_json::from_slice(&report.bytes[SIGNED_HEADER..])?;
    assert_eq!(
        fields,
        json!({"map":bob.map,"submission":fields["submission"],"reason":"other","details":details})
    );
    assert_eq!(send(&report)?.0, 200);
    bob.restart()?;
    let retry = bob.app.begin(&bob.map)?.unwrap();
    assert_eq!(retry.bytes[SIGNED_HEADER..], report.bytes[SIGNED_HEADER..]);
    let (code, reply) = send(&retry)?;
    let next = bob.app.receive(&bob.map, code, &reply)?.unwrap();
    let blank: Value = serde_json::from_slice(&next.bytes[SIGNED_HEADER..])?;
    assert_eq!(
        blank,
        json!({"map":bob.map,"submission":blank["submission"],"reason":"consent"})
    );
    bob.finish(Some(next))?;
    assert_eq!(bob.view()["failedReports"], 0);
    assert_eq!(bob.view()["pending"], 0);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn only_a_matching_delivery_result_can_end_local_access_or_consume_a_report() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let op = bob.view()["title"]["op"].clone();
    bob.act(json!({"action":"report","op":op,"reason":"other"}))?;
    bob.act(add("Offline work"))?;
    let original = bob.view();
    for body in [b"".as_slice(), b"<html>Gone</html>", b"{}"] {
        let fetch = bob.app.begin(&bob.map)?.unwrap();
        assert_eq!(fetch.path, "/v1/maps/fetch");
        assert!(bob.app.receive(&bob.map, 410, body).is_err());
        bob.restart()?;
        assert_eq!(bob.view(), original);
    }
    alice.act(json!({"action":"remove","target":bob.id()}))?;
    alice.sync()?;
    let fetch = bob.app.begin(&bob.map)?.unwrap();
    let (code, removed) = send(&fetch)?;
    assert_eq!(code, 410);
    bob.restart()?;
    assert_eq!(bob.app.begin(&bob.map)?.unwrap().path, fetch.path);
    assert!(bob.app.receive(&bob.map, code, &removed).is_err());
    assert_eq!(bob.view(), original);
    let fetch = bob.app.begin(&bob.map)?.unwrap();
    let (code, removed) = send(&fetch)?;
    let report = bob.app.receive(&bob.map, code, &removed)?.unwrap();
    assert_eq!(report.path, "/v1/maps/report");
    assert!(bob.app.receive(&bob.map, 200, b"<html>OK</html>").is_err());
    bob.restart()?;
    assert_eq!(bob.view()["state"], "removed");
    assert_eq!(bob.view()["pending"], 1);
    bob.sync()?;
    assert_eq!(bob.view()["pending"], 0);
    assert_eq!(bob.view()["failedReports"], 0);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn removal_preserves_only_my_unsent_values_and_finishes_metadata_reports() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let (_, link) = alice.invite()?;
    alice.act(add("From the group"))?;
    let shared = alice.act(json!({"action":"create_list", "name":"Shared parent"}))?;
    alice.sync()?;
    bob.sync()?;
    let report_op = bob.view()["places"][0]["op"].clone();
    bob.act(json!({"action":"report","op":report_op,"reason":"consent"}))?;
    bob.act(json!({"action":"rename","title":"Offline title"}))?;
    let personal =
        bob.act(json!({"action":"create_list", "parent": shared, "name":"Earlier name"}))?;
    bob.act(json!({"action":"rename_list", "id":personal, "name":"Final list"}))?;
    let deleted = bob.act(json!({"action":"create_list", "name":"Deleted list"}))?;
    bob.act(json!({"action":"delete_list", "id":deleted}))?;
    bob.act(add("Deleted"))?;
    bob.act(json!({"action":"delete","id":"Deleted"}))?;
    let mut draft = add("Draft");
    draft["list"] = json!(personal);
    bob.act(draft)?;
    let mut place = add("Draft")["place"].clone();
    place["name"] = "Final name".into();
    bob.act(json!({"action":"update","place":place,"list":personal}))?;
    alice.act(json!({"action":"remove","target":bob.id()}))?;
    alice.sync()?;
    let fetch = bob.app.begin(&bob.map)?.unwrap();
    let (status, bytes) = send(&fetch)?;
    assert_eq!(status, 410);
    let outgoing = bob.app.receive(&bob.map, status, &bytes)?.unwrap();
    assert_eq!(outgoing.path, "/v1/maps/report");
    assert_eq!(send(&outgoing)?.0, 200);
    bob.restart()?; // Ack lost. Only the metadata report can be retried.
    let removed = bob.view();
    assert_eq!(removed["state"], "removed");
    assert_eq!(removed["discarded"], true);
    assert_eq!(removed["draftTitle"], "Offline title");
    assert_eq!(removed["draftLists"], json!(["Final list"]));
    assert_eq!(removed["draftPlaces"], json!([place]));
    assert_eq!(removed["pending"], 1);
    for key in [
        "members", "places", "lists", "title", "links", "role", "requests",
    ] {
        assert!(removed.get(key).is_none());
    }
    let retry = bob.app.begin(&bob.map)?.unwrap();
    assert_eq!(retry.path, "/v1/maps/report");
    assert_eq!(
        &retry.bytes[SIGNED_HEADER..],
        &outgoing.bytes[SIGNED_HEADER..]
    );
    bob.finish(Some(retry))?;
    bob.restart()?;
    assert!(bob.app.begin(&bob.map)?.is_none());
    assert_eq!(bob.view()["pending"], 0);
    assert_eq!(bob.view()["reports"], 1);
    assert_eq!(bob.view()["failedReports"], 0);
    assert_eq!(bob.view()["needsDismissal"], true);
    assert!(bob.act(add("Too late")).is_err());
    assert!(bob.join(&link).is_err());
    bob.act(json!({"action":"forget"}))?;
    bob.join(&link)?;
    alice.approve(&bob, "viewer")?;
    bob.sync()?;
    assert_eq!(bob.view()["role"], "viewer");
    assert_eq!(bob.view()["places"].as_array().unwrap().len(), 1);
    assert_eq!(bob.view()["title"]["value"], TITLE);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn removal_makes_ineligible_request_reports_visible_as_failed() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let (_, link) = alice.invite()?;
    let mut cam = Phone::new()?;
    cam.join(&link)?;
    bob.sync()?;
    let op = bob.view()["requests"][0]["request"].clone();
    bob.act(json!({"action":"report","op":op,"reason":"other"}))?;
    let fetch = bob.app.begin(&bob.map)?.unwrap();
    let (status, bytes) = send(&fetch)?;
    let outgoing = bob.app.receive(&bob.map, status, &bytes)?.unwrap();
    assert_eq!(outgoing.path, "/v1/maps/report");
    // Access changes while an in-flight report still expects a response.
    alice.act(json!({"action":"remove","target":bob.id()}))?;
    alice.sync()?;
    bob.finish(Some(outgoing))?;
    bob.restart()?;
    assert_eq!(bob.view()["state"], "removed");
    assert_eq!(bob.view()["failedReports"], 1);
    assert_eq!(bob.view()["pending"], 0);
    assert!(bob.app.begin(&bob.map)?.is_none());
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn rejoining_before_departure_finishes_does_not_look_like_a_decline() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let (_, link) = alice.invite()?;
    bob.act(json!({"action":"leave"}))?;
    bob.sync()?;
    assert_eq!(bob.view()["state"], "left");
    bob.join(&link)?;
    assert_eq!(bob.view()["state"], "conflict");
    alice.sync()?;
    assert_eq!(alice.view()["requests"], json!([]));
    bob.join(&link)?;
    alice.sync()?;
    assert_eq!(alice.view()["requests"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn a_failed_request_report_stays_visible_after_leaving() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let (_, link) = alice.invite()?;
    let mut guest = Phone::new()?;
    guest.join(&link)?;
    bob.sync()?;
    let op = bob.view()["requests"][0]["request"].clone();
    bob.act(json!({"action":"report","op":op,"reason":"other"}))?;
    bob.act(json!({"action":"leave"}))?;
    alice.act(json!({"action":"set_role","target":bob.id(),"role":"viewer"}))?;
    alice.sync()?;
    bob.sync()?;
    bob.restart()?;
    assert_eq!(bob.view()["state"], "left");
    assert_eq!(bob.view()["failedReports"], 1);
    assert!(bob.view()["places"].is_null());
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn access_changes_end_at_removal_even_when_rejoining_on_the_same_page() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let mut cam = Phone::new()?;
    let (_, link) = bob.invite()?;
    cam.join(&link)?;
    bob.approve(&cam, "viewer")?;
    cam.sync()?;
    alice.sync()?;
    let seen = alice.view()["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == cam.id())
        .unwrap()["op"]
        .clone();
    let promote = json!({"action":"set_role","target":cam.id(),"role":"admin","expected_op":seen});
    let remove = json!({"action":"remove","target":cam.id(),"expected_op":seen});
    alice.act(promote.clone())?;
    alice.act(remove.clone())?;
    alice.act(add("Station"))?;
    // Alice remains offline across the removal and fresh admission.
    bob.act(json!({"action":"remove","target":cam.id()}))?;
    bob.sync()?;
    cam.sync()?;
    assert_eq!(cam.view()["state"], "removed");
    cam.join(&link)?;
    bob.approve(&cam, "viewer")?;
    cam.sync()?;
    assert_eq!(cam.view()["role"], "viewer");
    alice.restart()?;
    alice.sync()?;
    cam.sync()?;
    assert_eq!(cam.view()["role"], "viewer");
    assert_eq!(cam.view()["places"][0]["value"]["name"], "Station");
    assert_eq!(alice.view()["pending"], 0);
    assert_eq!(alice.view()["discarded"], true);
    // Confirming a dialog opened before the removal cannot target the
    // new membership either.
    assert!(alice.act(promote).is_err());
    assert!(alice.act(remove).is_err());
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn removal_supersedes_offline_and_uncertain_promotions() -> Result<()> {
    for staged in [false, true] {
        let (mut alice, mut bob) = editors()?;
        alice.act(json!({"action":"set_role","target":bob.id(),"role":"viewer"}))?;
        alice.sync()?;
        bob.sync()?;
        assert_eq!(bob.view()["role"], "viewer");
        alice.act(json!({"action":"set_role","target":bob.id(),"role":"admin"}))?;
        let delayed = staged.then(|| alice.staged()).transpose()?;
        alice.act(json!({"action":"remove","target":bob.id()}))?;
        alice.restart()?;
        if let Some(delayed) = delayed {
            let withdraw = alice.app.begin(&alice.map)?.unwrap();
            assert_eq!(withdraw.path, "/v1/maps/withdraw");
            alice.finish(Some(withdraw))?;
            assert_ne!(send(&delayed)?.0, 200);
        } else {
            // Only the first append reaches the service before we lose the
            // network. There must never be an intermediate editor grant.
            let first = alice.staged()?;
            assert_eq!(send(&first)?.0, 200);
        }
        bob.sync()?;
        assert_eq!(bob.view()["state"], "removed");
        alice.restart()?;
        alice.sync()?;
        assert_eq!(alice.view()["pending"], 0);
    }
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn blocking_during_a_conflict_does_not_retire_the_next_approval() -> Result<()> {
    let (mut alice, mut bob, mut cam) = (Phone::new()?, Phone::new()?, Phone::new()?);
    alice.create()?;
    let (_, link) = alice.invite()?;
    bob.join(&link)?;
    cam.join(&link)?;
    alice.sync()?;
    for guest in [&bob, &cam] {
        alice.act(json!({"action":"approve","request":guest.view()["request"],"role":"viewer"}))?;
    }
    let first = alice.staged()?;
    bob.act(json!({"action":"cancel"}))?;
    bob.sync()?;
    let (status, body) = send(&first)?;
    assert_eq!(status, 409);
    let fetch = alice.app.receive(&alice.map, status, &body)?.unwrap();
    assert_eq!(fetch.path, "/v1/maps/fetch");
    alice.app.set_blocked(vec![bob.id()])?;
    alice.finish(Some(fetch))?;
    cam.sync()?;
    assert_eq!(cam.view()["role"], "viewer");
    assert_eq!(bob.view()["state"], "cancelled");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn unblocking_never_restores_a_cancelled_grant_or_join() -> Result<()> {
    let (mut alice, mut bob) = (Phone::new()?, Phone::new()?);
    alice.create()?;
    let (_, link) = alice.invite()?;
    bob.map = bob.act(json!({"action":"join","fragment":link,"name":DISPLAY}))?;
    let _join = bob.app.begin(&bob.map)?.unwrap();
    bob.app.set_blocked(vec![alice.id()])?;
    let cancel = bob.app.begin(&bob.map)?.unwrap();
    assert_eq!(cancel.path, "/v1/maps/cancel");
    assert_eq!(send(&cancel)?.0, 200);
    // The reply was lost. Unblocking must not resubmit the join.
    bob.restart()?;
    bob.app.set_blocked(vec![])?;
    let retry = bob.app.begin(&bob.map)?.unwrap();
    assert_eq!(retry.path, "/v1/maps/cancel");
    bob.finish(Some(retry))?;
    assert_eq!(bob.view()["state"], "cancelled");

    bob.join(&link)?;
    alice.sync()?;
    let request = bob.view()["request"].clone();
    let approval = json!({"action":"approve","request":request,"role":"viewer"});
    alice.act(approval.clone())?;
    let _approval = alice.staged()?;
    alice.app.set_blocked(vec![bob.id()])?;
    let withdraw = alice.app.begin(&alice.map)?.unwrap();
    assert_eq!(withdraw.path, "/v1/maps/withdraw");
    // No network at all this time. The client must remember the decision
    // without relying on a server-side cancellation.
    alice.restart()?;
    alice.app.set_blocked(vec![])?;
    let retry = alice.app.begin(&alice.map)?.unwrap();
    assert_eq!(retry.path, "/v1/maps/withdraw");
    alice.finish(Some(retry))?;
    bob.sync()?;
    assert_eq!(bob.view()["state"], "joining");
    alice.act(approval)?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["role"], "viewer");

    // A later promotion can be waiting behind other work. Blocking and
    // unblocking offline also cancels grants that never got to the network.
    alice.act(add("First"))?;
    alice.act(json!({"action":"set_role","target":bob.id(),"role":"admin"}))?;
    alice.app.set_blocked(vec![bob.id()])?;
    alice.app.set_blocked(vec![])?;
    alice.restart()?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["role"], "viewer");
    assert_eq!(bob.view()["places"][0]["value"]["id"], "First");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn blocking_preserves_demotions_and_removals_but_withdraws_promotions() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let (_, link) = bob.reset()?;
    alice.sync()?;
    let demote = json!({"action":"set_role","target":bob.id(),"role":"viewer"});
    let promote = json!({"action":"set_role","target":bob.id(),"role":"admin"});
    alice.act(demote.clone())?;
    alice.app.set_blocked(vec![bob.id()])?;
    bob.act(json!({"action":"profile","name":"Bob"}))?;
    bob.sync()?;
    alice.restart()?;
    alice.app.set_blocked(vec![bob.id()])?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["role"], "viewer");
    assert_eq!(alice.view()["discarded"], false);
    assert!(alice.act(promote.clone()).is_err());
    let mut cam = Phone::new()?;
    cam.join(&link)?;
    assert_eq!(cam.view()["state"], "revoked");

    alice.app.set_blocked(vec![])?;
    alice.act(promote.clone())?;
    let delayed = alice.staged()?;
    alice.restart()?;
    alice.app.set_blocked(vec![bob.id()])?;
    let withdrawal = alice.app.begin(&alice.map)?.unwrap();
    assert_eq!(withdrawal.path, "/v1/maps/withdraw");
    assert_eq!(send(&withdrawal)?.0, 200);
    // The service recorded the withdrawal but its acknowledgement was
    // lost. Even unblocked, the next turn must only resolve its outcome.
    alice.restart()?;
    alice.app.set_blocked(vec![])?;
    alice.act(add("Still syncing"))?;
    let retry = alice.app.begin(&alice.map)?.unwrap();
    assert_eq!(retry.path, "/v1/maps/withdraw");
    alice.finish(Some(retry))?;
    assert_eq!(send(&delayed)?.0, 409);
    bob.sync()?;
    assert_eq!(bob.view()["role"], "viewer");
    assert_eq!(bob.view()["places"][0]["value"]["id"], "Still syncing");

    alice.act(promote)?;
    alice.sync()?;
    alice.app.set_blocked(vec![bob.id()])?;
    alice.act(demote)?;
    let request = alice.staged()?;
    assert_eq!(send(&request)?.0, 200);
    alice.restart()?;
    alice.app.set_blocked(vec![bob.id()])?;
    let resend = alice.app.begin(&alice.map)?.unwrap();
    assert_eq!(resend.path, "/v1/maps/append");
    alice.finish(Some(resend))?;
    bob.sync()?;
    assert_eq!(bob.view()["role"], "viewer");
    alice.act(json!({"action":"remove","target":bob.id()}))?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["state"], "removed");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn collaborative_map() -> Result<()> {
    let (mut alice, mut bob, mut cam) = (Phone::new()?, Phone::new()?, Phone::new()?);
    alice.create()?;
    alice.act(add("North"))?;
    let (_, link) = alice.invite()?;
    bob.join(&link)?;
    bob.restart()?;
    assert_eq!(bob.view()["state"], "joining");
    alice.approve(&bob, "admin")?;
    bob.sync()?;
    assert_eq!(bob.view()["title"]["value"], TITLE);
    assert_eq!(bob.view()["role"], "admin");

    // Both devices have read the same head. Deliver one update, lose the
    // acknowledgement, restart it and retry. The competing append must rebase.
    alice.act(add("West"))?;
    bob.act(add("East"))?;
    let pending = alice.staged()?;
    let other = bob.staged()?;
    assert_eq!(send(&pending)?.0, 200);
    let (code, body) = send(&other)?;
    assert_eq!(code, 409);
    let next = bob.app.receive(&bob.map, code, &body)?;
    bob.finish(next)?;
    alice.restart()?;
    let retry = alice.app.begin(&alice.map)?.unwrap();
    assert_eq!(
        &pending.bytes[SIGNED_HEADER..],
        &retry.bytes[SIGNED_HEADER..]
    );
    assert_ne!(pending.bytes, retry.bytes);
    alice.finish(Some(retry))?;
    assert_eq!(alice.view()["places"], bob.view()["places"]);
    assert_eq!(alice.view()["places"].as_array().unwrap().len(), 3);

    let (id, view) = bob.reset()?;
    cam.join(&view)?;
    // Bob last reset the link. Even if Alice has blocked Bob, she can
    // still review Cam's request. Bob is also editing offline while Alice
    // resets the Loro history for that new member.
    bob.act(add("South"))?;
    alice.app.set_blocked(vec![bob.id()])?;
    alice.approve(&cam, "viewer")?;
    alice.app.set_blocked(vec![])?;
    cam.sync()?;
    assert_eq!(cam.view()["role"], "viewer");
    assert!(cam.act(add("unauthorized")).is_err());
    assert!(cam.act(json!({"action":"invite"})).is_err());
    assert!(cam.view()["link"].is_null());
    assert!(cam.app.fragment(&cam.map, &id).is_err());
    assert!(cam.act(json!({"action":"reset_link","invite":id})).is_err());
    assert!(
        cam.act(json!({"action":"remove","target":alice.id()}))
            .is_err()
    );
    bob.sync()?;
    cam.sync()?;
    assert_eq!(cam.view()["places"], bob.view()["places"]);
    assert_eq!(cam.view()["places"].as_array().unwrap().len(), 4);
    let first = &cam.view()["places"][0];
    cam.act(json!({"action":"report","op":first["op"],"reason":"offensive"}))?;
    cam.sync()?;

    // Blocking filters only the current author's values. A later edit by
    // somebody else can make an item visible again.
    cam.app.set_blocked(vec![alice.id()])?;
    assert!(cam.view()["title"].is_null());
    assert_eq!(cam.view()["places"].as_array().unwrap().len(), 2);
    assert!(
        cam.view()["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == alice.id() && m["name"] == "")
    );
    let mut place = first["value"].clone();
    place["note"] = json!("a different editor");
    bob.act(json!({"action":"update","place":place}))?;
    bob.sync()?;
    cam.sync()?;
    assert_eq!(cam.view()["places"].as_array().unwrap().len(), 3);

    // Pending work from a demoted editor cannot be posted. Their links
    // disappear from every client's authenticated policy.
    bob.act(add("forbidden"))?;
    alice.act(json!({"action":"set_role","target":bob.id(),"role":"viewer"}))?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["role"], "viewer");
    assert_eq!(bob.view()["discarded"], true);
    assert_eq!(bob.view()["places"].as_array().unwrap().len(), 4);
    let mut late = Phone::new()?;
    late.join(&view)?;
    assert_eq!(late.view()["state"], "revoked");

    // A Leave is not itself an MLS removal. Finish that epoch change
    // before publishing offline changes, including a viewer's profile.
    alice.act(add("After departure"))?;
    bob.act(json!({"action":"profile","name":"Later"}))?;
    cam.act(json!({"action":"leave"}))?;
    cam.sync()?;
    assert_eq!(cam.view()["state"], "left");
    bob.sync()?;
    assert_eq!(bob.view()["pending"], 1);
    let removal = alice.staged()?;
    let body: Value = serde_json::from_slice(&removal.bytes[SIGNED_HEADER..])?;
    assert_eq!(body["kind"], "remove");
    assert_eq!(body["target"], cam.id());
    alice.finish(Some(removal))?;
    bob.sync()?;
    assert_eq!(bob.view()["pending"], 0);
    assert_eq!(bob.view()["places"], alice.view()["places"]);

    alice.act(json!({"action":"remove","target":bob.id()}))?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["state"], "removed");
    alice.sync()?;
    assert_eq!(alice.view()["canClose"], true);
    alice.act(json!({"action":"close"}))?;
    alice.sync()?;
    assert_eq!(alice.app.take_updates()?.get(&alice.map), Some(&None));
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn an_editor_deletes_for_everyone_even_after_a_lost_acknowledgement() -> Result<()> {
    let (mut owner, mut editor) = editors()?;
    let (_, link) = owner.invite()?;
    let mut applicant = Phone::new()?;
    applicant.join(&link)?;
    editor.sync()?;
    assert_eq!(editor.view()["canClose"], true);

    let request = applicant.view()["request"].clone();
    editor.act(json!({"action":"approve","request":request,"role":"viewer"}))?;
    let delayed = editor.staged()?;
    editor.act(add("Never sent"))?;
    editor.act(json!({"action":"report_map","reason":"other"}))?;
    editor.act(json!({"action":"close"}))?;
    editor.restart()?;
    assert_eq!(editor.view()["state"], "deleting");
    assert!(editor.act(add("Too late")).is_err());

    let mut request = editor.app.begin(&editor.map)?.unwrap();
    for expected in ["withdraw", "fetch", "report"] {
        assert_eq!(request.path, format!("/v1/maps/{expected}"));
        let (status, response) = send(&request)?;
        assert_eq!(status, 200);
        request = editor.app.receive(&editor.map, status, &response)?.unwrap();
    }
    assert_eq!(send(&delayed)?.0, 409);
    assert_eq!(request.path, "/v1/maps/close");
    owner.act(add("Last online edit"))?;
    owner.sync()?;
    let (status, conflict) = send(&request)?;
    assert_eq!(status, 409);
    let fetch = editor.app.receive(&editor.map, status, &conflict)?.unwrap();
    assert_eq!(fetch.path, "/v1/maps/fetch");
    let (status, response) = send(&fetch)?;
    let close = editor.app.receive(&editor.map, status, &response)?.unwrap();
    assert_eq!(close.path, "/v1/maps/close");
    assert_eq!(send(&close)?.0, 200);

    // Restart before accepting the response. The retry must be identical
    // apart from the new transport nonce and signatures.
    editor.restart()?;
    let retry = editor.app.begin(&editor.map)?.unwrap();
    assert_eq!(retry.path, close.path);
    assert_eq!(&retry.bytes[SIGNED_HEADER..], &close.bytes[SIGNED_HEADER..]);
    editor.finish(Some(retry))?;
    assert_eq!(editor.app.take_updates()?.get(&editor.map), Some(&None));
    editor.restart()?;
    assert!(editor.app.take_updates()?.is_empty());

    // Another device can recover only its own unsent work and send its
    // offline report. All shared content is gone on the first sync.
    let op = owner.view()["places"][0]["op"].clone();
    owner.act(json!({"action":"report","op":op,"reason":"other"}))?;
    owner.act(add("Local draft"))?;
    owner.sync()?;
    let gone = owner.view();
    assert_eq!(gone["state"], "removed");
    assert!(gone.get("places").is_none());
    assert_eq!(gone["draftPlaces"].as_array().unwrap().len(), 1);
    assert_eq!(gone["draftPlaces"][0]["name"], "Local draft");
    assert_eq!(gone["reports"], 1);
    assert_eq!(gone["failedReports"], 0);
    assert_eq!(gone["pending"], 0);
    applicant.sync()?;
    assert_eq!(applicant.view()["state"], "revoked");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn a_demotion_retires_queued_actions_even_after_repromotion() -> Result<()> {
    let (mut owner, mut editor) = editors()?;
    let (_, link) = owner.invite()?;
    let mut guest = Phone::new()?;
    guest.join(&link)?;
    owner.approve(&guest, "viewer")?;
    guest.sync()?;
    editor.sync()?;
    let promote = json!({"action":"set_role","target":guest.id(),"role":"admin"});
    editor.act(promote.clone())?;
    owner.act(promote)?;
    owner.sync()?;
    owner.act(json!({"action":"set_role","target":guest.id(),"role":"viewer"}))?;
    owner.sync()?;
    editor.sync()?;
    guest.sync()?;
    assert_eq!(guest.view()["role"], "viewer");

    // Both role changes arrive in a single page after an offline close.
    editor.act(json!({"action":"close"}))?;
    for role in ["viewer", "admin"] {
        owner.act(json!({"action":"set_role","target":editor.id(),"role":role}))?;
        owner.sync()?;
    }
    editor.restart()?;
    editor.sync()?;
    assert_eq!(editor.view()["state"], "active");
    assert_eq!(editor.view()["canClose"], true);
    assert_eq!(editor.view()["discarded"], true);
    owner.sync()?;
    assert_eq!(owner.view()["state"], "active");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn copying_skips_existing_places_even_if_an_admission_rebuilds_history() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    bob.act(add("existing"))?;
    bob.sync()?;
    alice.sync()?;
    let mut duplicate = add("existing")["place"].clone();
    duplicate["note"] = json!("My unshared copy");
    let batch = |new: &str| json!({"action":"add_many","places":[duplicate,add(new)["place"]]});
    alice.app.set_blocked(vec![bob.id()])?;
    alice.act(batch("first"))?;
    assert_eq!(alice.view()["places"].as_array().unwrap().len(), 1);
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["places"][0]["value"]["note"], NOTE);
    alice.app.set_blocked(vec![])?;
    alice.act(batch("second"))?;
    bob.act(json!({"action":"delete","id":"existing"}))?;
    let (_, link) = bob.invite()?;
    let mut guest = Phone::new()?;
    guest.join(&link)?;
    bob.approve(&guest, "viewer")?;
    alice.restart()?;
    alice.sync()?;
    guest.sync()?;
    let view = guest.view();
    assert_eq!(view["places"].as_array().unwrap().len(), 2);
    assert_eq!(view["places"][0]["value"]["id"], "first");
    assert_eq!(view["places"][1]["value"]["id"], "second");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn a_queued_delete_does_not_target_a_replacement_on_fresh_history() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    for id in ["replaced", "new-local"] {
        bob.act(add(id))?;
    }
    bob.sync()?;
    alice.sync()?;
    for id in ["replaced", "new-local"] {
        alice.act(json!({"action":"delete","id":id}))?;
        bob.act(json!({"action":"delete","id":id}))?;
    }
    alice.act(add("new-local"))?;
    let mut note = add("new-local");
    note["action"] = json!("update");
    note["place"]["note"] = json!("Local note");
    alice.act(note)?;
    bob.act(add("replaced"))?;
    let (_, link) = bob.invite()?;
    let mut guest = Phone::new()?;
    guest.join(&link)?;
    bob.approve(&guest, "viewer")?;
    alice.sync()?;
    bob.sync()?;
    let view = bob.view();
    assert_eq!(view["places"].as_array().unwrap().len(), 2);
    assert_eq!(view["places"][0]["value"]["id"], "replaced");
    assert_eq!(view["places"][0]["author"], bob.id());
    assert_eq!(view["places"][1]["value"]["note"], "Local note");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn a_move_into_a_deleted_list_cannot_hide_or_replace_the_source() -> Result<()> {
    for admit in [false, true] {
        let (mut alice, mut bob) = editors()?;
        let parent = alice.act(json!({"action":"create_list","name":"Lunch"}))?;
        let saved = alice.act(json!({"action":"create_list","name":"Parks"}))?;
        for id in ["original", "copy"] {
            alice.act(add(id))?;
        }
        let mut park = add("park");
        park["list"] = json!(saved);
        alice.act(park)?;
        alice.sync()?;
        bob.sync()?;
        let before = alice.view()["places"].clone();
        let target = bob.act(json!({"action":"create_list","parent":parent,"name":"Tea"}))?;
        if !admit {
            bob.sync()?;
            alice.sync()?;
        }
        for id in ["original", "copy"] {
            bob.act(json!({"action":"move_place","id":id,"to":target}))?;
        }
        bob.act(json!({"action":"move_list","id":saved,"parent":target}))?;
        // The moves made room for an independent copy in the root list.
        // Neither its changes nor its deletion should affect the original.
        let mut copy = add("copy");
        copy["place"]["note"] = json!("Temporary copy");
        bob.act(copy)?;
        bob.act(json!({"action":"delete","id":"copy"}))?;
        bob.act(
            json!({"action":"add_many","places":[add("original")["place"],add("later")["place"]]}),
        )?;
        let mut update = add("original");
        update["action"] = json!("update");
        update["place"]["note"] = json!("Only for the imported copy");
        bob.act(update)?;
        alice.act(json!({"action":"delete_list","id":parent}))?;
        alice.sync()?;
        let mut guest = Phone::new()?;
        if admit {
            let (_, link) = alice.invite()?;
            guest.join(&link)?;
            alice.approve(&guest, "viewer")?;
        }
        bob.restart()?;
        bob.sync()?;
        alice.sync()?;
        let view = bob.view();
        assert_eq!(view["places"], alice.view()["places"]);
        assert_eq!(view["discarded"], true);
        assert_eq!(view["pending"], 0);
        let places = view["places"].as_array().unwrap();
        assert_eq!(places.len(), 4);
        assert_eq!(&places[..3], before.as_array().unwrap());
        assert_eq!(places[3]["value"]["id"], "later");
        assert_eq!(view["lists"].as_array().unwrap().len(), 1);
        assert_eq!(view["lists"][0]["id"], saved);
        assert!(view["lists"][0]["parent"].is_null());
        if admit {
            guest.sync()?;
            assert_eq!(guest.view()["places"], view["places"]);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn concurrent_moves_and_notes_keep_the_local_selection() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let target = alice.act(json!({"action":"create_list","name":"Tea"}))?;
    for id in ["root", "remote-move", "local-move"] {
        alice.act(add(id))?;
    }
    let mut hidden = add("target");
    hidden["list"] = json!(target);
    alice.act(hidden)?;
    alice.sync()?;
    bob.sync()?;
    let note = |id| {
        let mut update = add(id);
        update["action"] = json!("update");
        update["place"]["note"] = json!("Oolong");
        update
    };
    for id in ["local-move", "remote-move"] {
        bob.act(json!({"action":"visible","place":id,"show":true}))?;
        let relocate = json!({"action":"move_place","id":id,"to":target});
        if id == "local-move" {
            bob.act(relocate)?;
            alice.act(json!({"action":"rename","title":"Tea shops"}))?;
            alice.act(note(id))?;
        } else {
            bob.act(note(id))?;
            alice.act(relocate)?;
            let (_, link) = alice.invite()?;
            let mut guest = Phone::new()?;
            guest.join(&link)?;
            alice.approve(&guest, "viewer")?;
        }
        alice.sync()?;
        bob.restart()?;
        bob.sync()?;
        alice.sync()?;
        let view = bob.view();
        for place in view["places"].as_array().unwrap() {
            let selected = place["value"]["id"] == "local-move"
                || (id == "remote-move" && place["value"]["id"] == id);
            assert_eq!(place["visible"], selected, "selection after {id}");
            if selected {
                assert_eq!(place["list"], target);
                assert_eq!(place["value"]["note"], "Oolong");
            }
        }
        assert_eq!(view["places"].as_array().unwrap().len(), 4);
    }
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn failed_moves_cannot_overwrite_an_unrelated_copy_at_the_destination() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let list = bob.act(json!({"action":"create_list","name":"Cafés"}))?;
    for id in ["source-deleted", "destination-occupied"] {
        bob.act(add(id))?;
    }
    bob.sync()?;
    alice.sync()?;
    bob.act(json!({"action":"delete","id":"source-deleted"}))?;
    for id in ["source-deleted", "destination-occupied"] {
        alice.act(json!({"action":"move_place","id":id,"to":list}))?;
        let mut update = add(id);
        update["action"] = json!("update");
        update["list"] = json!(list);
        update["place"]["note"] = json!("My note on the moved copy");
        alice.act(update)?;
        let mut other = add(id);
        other["list"] = json!(list);
        bob.act(other)?;
    }
    let (_, link) = bob.invite()?;
    let mut guest = Phone::new()?;
    guest.join(&link)?;
    bob.approve(&guest, "viewer")?;
    alice.sync()?;
    bob.sync()?;
    let view = alice.view();
    assert_eq!(view["discarded"], true);
    assert_eq!(view["places"], bob.view()["places"]);
    assert_eq!(view["places"].as_array().unwrap().len(), 3);
    for p in view["places"].as_array().unwrap() {
        assert_eq!(p["author"], bob.id());
        assert_eq!(p["value"]["note"], NOTE);
    }
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn concurrent_relocation_and_note_follow_the_same_copy_in_either_order() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let target = alice.act(json!({"action":"create_list","name":"Tea"}))?;
    let other = alice.act(json!({"action":"create_list","name":"Lunch"}))?;
    for id in ["move-first", "note-first"] {
        alice.act(add(id))?;
        let mut copy = add(id);
        copy["list"] = json!(other);
        alice.act(copy)?;
    }
    alice.sync()?;
    bob.sync()?;
    for id in ["move-first", "note-first"] {
        alice.act(json!({"action":"move_place","id":id,"to":target}))?;
        let mut update = add(id);
        update["action"] = json!("update");
        update["place"]["note"] = json!("Get the oolong");
        bob.act(update)?;
        if id == "move-first" {
            alice.sync()?;
            bob.restart()?;
            bob.sync()?;
            alice.sync()?;
        } else {
            bob.sync()?;
            alice.restart()?;
            alice.sync()?;
            bob.sync()?;
        }
        let view = alice.view();
        assert_eq!(view["places"], bob.view()["places"]);
        let places = view["places"].as_array().unwrap();
        assert_eq!(places.len(), 4);
        let moved = places
            .iter()
            .find(|p| p["list"] == target && p["value"]["id"] == id)
            .context("missing moved copy")?;
        assert_eq!(moved["value"]["note"], "Get the oolong");
        assert_eq!(moved["author"], bob.id());
        let independent = places
            .iter()
            .find(|p| p["list"] == other && p["value"]["id"] == id)
            .context("missing independent copy")?;
        assert_eq!(independent["value"]["note"], NOTE);
    }
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn losing_admin_access_cancels_an_offline_deletion() -> Result<()> {
    let (mut owner, mut editor) = editors()?;
    editor.act(json!({"action":"close"}))?;
    owner.act(json!({"action":"set_role","target":editor.id(),"role":"viewer"}))?;
    owner.sync()?;
    editor.sync()?;
    assert_eq!(editor.view()["state"], "active");
    assert_eq!(editor.view()["canClose"], false);
    assert_eq!(editor.view()["discarded"], true);
    assert!(editor.act(json!({"action":"close"})).is_err());
    owner.act(add("Still here"))?;
    owner.sync()?;
    editor.sync()?;
    assert_eq!(editor.view()["places"], owner.view()["places"]);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn first_share_and_reset_converge_across_editors_and_restarts() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let mut cam = Phone::new()?;
    let (_, original) = alice.invite()?;
    cam.join(&original)?;
    bob.approve(&cam, "admin")?;
    cam.sync()?;
    // With the original issuer demoted there is no current link.
    bob.act(json!({"action":"set_role", "target":alice.id(),"role":"viewer"}))?;
    bob.sync()?;
    cam.sync()?;
    assert!(bob.view()["link"].is_null());
    assert!(cam.view()["link"].is_null());
    let mut guest = Phone::new()?;
    for action in [json!({"action":"invite"}), json!({"action":"reset_link"})] {
        let mut action = action;
        if action["action"] == "reset_link" {
            let (id, link) = bob.invite()?;
            guest.join(&link)?;
            bob.sync()?;
            cam.sync()?;
            assert_eq!(cam.view()["requests"][0]["id"], guest.id());
            action["invite"] = json!(id);
        }
        let winner = bob.act(action.clone())?;
        let loser = cam.act(action.clone())?;
        assert_ne!(winner, loser);
        assert_eq!(cam.act(json!({"action":"invite"}))?, loser);
        assert!(cam.view()["requests"].as_array().unwrap().is_empty());
        let first = bob.staged()?;
        let other = cam.staged()?;
        bob.finish(Some(first))?;
        cam.finish(Some(other))?;
        cam.restart()?;
        let (id, url) = cam.invite()?;
        assert_eq!(id, winner);
        assert_eq!(url, bob.invite()?.1);
        assert_eq!(cam.view()["pending"], 0);
        assert_eq!(cam.view()["discarded"], false);
        if action["action"] == "reset_link" {
            assert!(cam.act(action).is_err());
            guest.sync()?;
            assert_eq!(guest.view()["state"], "revoked");
        }
    }
    // A delayed approval cannot revive an old request after a reset.
    guest.join(&cam.invite()?.1)?;
    cam.sync()?;
    cam.act(json!({"action":"approve","request":guest.view()["request"],"role":"viewer"}))?;
    let approval = cam.staged()?;
    let (_, fresh) = bob.reset()?;
    cam.finish(Some(approval))?;
    guest.sync()?;
    assert_eq!(guest.view()["state"], "revoked");
    assert_eq!(cam.invite()?.1, fresh);
    assert_eq!(cam.view()["members"].as_array().unwrap().len(), 3);
    guest.join(&fresh)?;
    cam.approve(&guest, "viewer")?;
    guest.sync()?;
    assert_eq!(guest.view()["role"], "viewer");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn consent_and_revocation() -> Result<()> {
    let (mut alice, mut bob, mut cam) = (Phone::new()?, Phone::new()?, Phone::new()?);
    alice.create()?;
    let (link_id, link) = alice.invite()?;
    bob.join(&link)?;
    alice.sync()?;
    assert_eq!(alice.view()["requests"][0]["id"], bob.id());
    assert_eq!(alice.view()["requests"][0]["name"], DISPLAY);
    assert_eq!(bob.view()["requestName"], DISPLAY);
    bob.act(json!({"action":"profile","name":"🐢 Updated"}))?;
    assert_eq!(bob.view()["joiningName"], "🐢 Updated");
    assert_eq!(bob.view()["requestName"], DISPLAY);
    let request = alice.view()["requests"][0]["request"].clone();
    alice.act(json!({"action":"approve","request":request,"role":"admin"}))?;
    let delayed = alice.staged()?;
    bob.act(json!({"action":"cancel"}))?;
    bob.sync()?;
    assert_eq!(bob.view()["state"], "cancelled");
    alice.finish(Some(delayed))?;
    assert_eq!(alice.view()["members"].as_array().unwrap().len(), 1);
    bob.join(&link)?;
    alice.sync()?;
    let request = alice.view()["requests"][0]["request"].clone();
    alice.act(json!({"action":"decline","request":request}))?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["state"], "declined");

    bob.join(&link)?;
    alice.sync()?;
    let request = alice.view()["requests"][0]["request"].clone();
    alice.act(json!({"action":"approve","request":request,"role":"admin"}))?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["role"], "admin");
    cam.join(&link)?;
    assert_eq!(bob.invite()?.1, link);
    bob.act(json!({"action":"reset_link","invite":link_id}))?;
    bob.sync()?;
    alice.sync()?;
    assert!(alice.app.fragment(&alice.map, &link_id).is_err());
    cam.sync()?;
    assert_eq!(cam.view()["state"], "revoked");

    let (_, replacement) = alice.reset()?;
    cam.app.set_blocked(vec![alice.id()])?;
    assert!(cam.join(&replacement).is_err());
    // Changing the displayed issuer to an unblocked installation cannot
    // trick another online editor into admitting this applicant.
    let mut forged = URL_SAFE_NO_PAD.decode(&replacement)?;
    forged[34..66].copy_from_slice(&hex::decode(bob.id())?);
    cam.join(&URL_SAFE_NO_PAD.encode(forged))?;
    assert_eq!(cam.view()["state"], "revoked");
    bob.sync()?;
    assert_eq!(bob.view()["members"].as_array().unwrap().len(), 2);
    cam.app.set_blocked(vec![])?;
    cam.join(&replacement)?;
    alice.app.set_blocked(vec![cam.id()])?;
    alice.sync()?;
    cam.sync()?;
    assert_eq!(cam.view()["state"], "joining");
    bob.approve(&cam, "viewer")?;
    // A different admin admitted the applicant before their cancellation
    // could arrive. The app must leave without publishing their profile.
    cam.act(json!({"action":"cancel"}))?;
    cam.sync()?;
    assert_eq!(cam.view()["state"], "left");
    bob.sync()?;
    assert_eq!(bob.view()["members"].as_array().unwrap().len(), 2);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn pending_requests_require_a_matching_link_identity_and_key_package() -> Result<()> {
    let (mut alice, mut bob, mut cam) = (Phone::new()?, Phone::new()?, Phone::new()?);
    alice.create()?;
    assert!(
        alice
            .act(json!({"action":"invite","mode":"admin"}))
            .is_err()
    );
    let (_, link) = alice.invite()?;
    bob.join(&link)?;
    cam.join(&link)?;
    let before = alice.view();

    // Start with two valid requests. Mismatched fields must be rejected by
    // the editor before it creates any Commit, Welcome or encrypted snapshot.
    for fields in [
        &["invite"][..],
        &["request"],
        &["applicant"],
        &["package"],
        &["proof"],
        &["applicant", "package"],
    ] {
        let fetch = alice.app.begin(&alice.map)?.unwrap();
        let (status, body) = send(&fetch)?;
        let waiting = alice.app.receive(&alice.map, status, &body)?.unwrap();
        assert_eq!(waiting.path, "/v1/maps/waiting");
        let (status, body) = send(&waiting)?;
        let response: Value = serde_json::from_slice(&body)?;
        let requests = response["requests"].as_array().unwrap();
        assert_eq!(requests.len(), 2);
        let mut item = requests[0].clone();
        for &field in fields {
            if field == "invite" {
                item[field] = requests[1]["request"].clone();
            } else {
                assert_ne!(requests[0][field], requests[1][field]);
                item[field] = requests[1][field].clone();
            }
        }
        let reply = serde_json::to_vec(&json!({"requests":[item]}))?;
        assert!(alice.app.receive(&alice.map, status, &reply)?.is_none());
        alice.restart()?;
        assert_eq!(alice.view(), before);
    }
    alice.sync()?;
    bob.sync()?;
    cam.sync()?;
    assert_eq!(alice.view()["requests"].as_array().unwrap().len(), 2);
    assert_eq!(bob.view()["state"], "joining");
    assert_eq!(cam.view()["state"], "joining");
    alice.approve(&bob, "viewer")?;
    alice.approve(&cam, "admin")?;
    bob.sync()?;
    cam.sync()?;
    assert_eq!(bob.view()["role"], "viewer");
    assert_eq!(cam.view()["role"], "admin");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn members_and_joiners_check_the_same_authenticated_admission() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let (_, link) = alice.invite()?;
    bob.sync()?;
    let mut cam = Phone::new()?;
    cam.join(&link)?;
    alice.sync()?;
    let request = alice.view()["requests"][0]["request"].clone();
    alice.act(json!({"action":"approve","request":request,"role":"viewer"}))?;
    alice.sync()?;

    let fetch = bob.app.begin(&bob.map)?.unwrap();
    let page: Value = serde_json::from_slice(&send(&fetch)?.1)?;
    assert_eq!(page["events"][0]["kind"], "admit");
    let status = cam.app.begin(&cam.map)?.unwrap();
    let welcome: Value = serde_json::from_slice(&send(&status)?.1)?;
    assert_eq!(welcome["state"], "admitted");
    assert_eq!(welcome["role"], "viewer");
    // Both the existing member and the applicant have a valid encrypted
    // snapshot. Neither can rely on the service's description of it.
    for (field, value) in [
        ("role", json!("admin")),
        ("sender", json!(bob.id())),
        ("snapshot", page["events"][0]["body"].clone()),
    ] {
        let mut altered = page.clone();
        altered["events"][0][field] = value.clone();
        bob.reject_reply("/v1/maps/fetch", &altered)?;
        let mut altered = welcome.clone();
        altered[field] = value;
        cam.reject_reply("/v1/maps/status", &altered)?;
    }
    bob.sync()?;
    cam.sync()?;
    assert_eq!(cam.view()["role"], "viewer");
    assert_eq!(bob.view()["members"].as_array().unwrap().len(), 3);
    assert_eq!(cam.view()["title"], alice.view()["title"]);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn edits_and_role_changes_require_the_authenticated_author_and_context() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let (_, link) = alice.invite()?;
    let mut cam = Phone::new()?;
    cam.join(&link)?;
    alice.approve(&cam, "viewer")?;
    cam.sync()?;
    bob.sync()?;
    alice.sync()?;
    alice.act(add("River"))?;
    alice.act(json!({"action":"set_role","target":cam.id(),"role":"admin"}))?;
    alice.sync()?;
    let fetch = bob.app.begin(&bob.map)?.unwrap();
    let page: Value = serde_json::from_slice(&send(&fetch)?.1)?;
    assert_eq!(page["events"][0]["kind"], "edit");
    assert_eq!(page["events"][1]["kind"], "role");
    // Even a valid first edit stays unpublished on failure of the second
    // event. The unmodified page must still work after all the restarts.
    for (index, field, value) in [
        (0, "sender", json!(cam.id())),
        (0, "op", page["events"][1]["op"].clone()),
        (0, "body", page["events"][1]["body"].clone()),
        (1, "role", json!("viewer")),
        (1, "target", json!(bob.id())),
        (1, "sender", json!(bob.id())),
    ] {
        let mut altered = page.clone();
        altered["events"][index][field] = value;
        bob.reject_reply("/v1/maps/fetch", &altered)?;
    }
    bob.sync()?;
    cam.sync()?;
    assert_eq!(cam.view()["role"], "admin");
    assert_eq!(bob.view()["places"], alice.view()["places"]);
    assert_eq!(bob.view()["members"], alice.view()["members"]);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn a_broken_viewer_cannot_freeze_the_map_or_bypass_authentication() -> Result<()> {
    let (mut alice, mut bob) = (Phone::new()?, Phone::new()?);
    alice.create()?;
    let (_, link) = alice.invite()?;
    bob.join(&link)?;
    alice.approve(&bob, "viewer")?;
    bob.sync()?;
    alice.sync()?;
    let who = sharing_identity::Identity::from_seed(&bob.seed);
    let map = bob.map.clone();
    let malformed = |kind: &str, expected: u64| -> Result<Request> {
        let mut id = [0; 16];
        getrandom::fill(&mut id).unwrap();
        let fields = json!({"map":map, "op":hex::encode(id), "expected":expected,
                            "kind":kind, "body":URL_SAFE_NO_PAD.encode(b"invalid MLS")});
        Request::sign(&who, "append", &serde_json::to_vec(&fields)?)
    };
    let fetch = alice.app.begin(&alice.map)?.unwrap();
    let head = serde_json::from_slice::<Value>(&send(&fetch)?.1)?["head"]
        .as_u64()
        .unwrap();
    assert_eq!(transmit(&malformed("edit", head)?)?.0, 403);
    assert_eq!(transmit(&malformed("profile", head)?)?.0, 200);

    // An untrusted relay may not alter the label, sender, operation or
    // ciphertext of a member's event and make us skip an invalid message.
    for (field, value) in [
        ("kind", json!("leave")),
        ("op", json!("f".repeat(32))),
        ("sender", json!(alice.id())),
        (
            "body",
            json!(URL_SAFE_NO_PAD.encode(b"not a signed message")),
        ),
    ] {
        let request = alice.app.begin(&alice.map)?.unwrap();
        let (code, bytes) = send(&request)?;
        assert_eq!(code, 200);
        let mut changed = serde_json::from_slice::<Value>(&bytes)?;
        assert_eq!(changed["events"][0]["kind"], "profile");
        changed["events"][0][field] = value;
        assert!(
            alice
                .app
                .receive(&alice.map, code, &serde_json::to_vec(&changed)?)
                .is_err()
        );
        alice.restart()?;
    }

    alice.sync()?;
    assert!(
        alice.view()["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == bob.id() && m["name"] == DISPLAY)
    );
    alice.act(add("Still working"))?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["places"], alice.view()["places"]);
    assert_eq!(transmit(&malformed("leave", head + 2)?)?.0, 200);
    alice.sync()?;
    assert_eq!(alice.view()["canClose"], true);
    bob.sync()?;
    assert_eq!(bob.view()["state"], "removed");
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn blocking_does_not_retry_an_uncertain_join_or_admission() -> Result<()> {
    let (mut alice, mut bob) = (Phone::new()?, Phone::new()?);
    alice.create()?;
    let (_, link) = alice.invite()?;

    // Cancellation overtakes a delayed join. The installer must never
    // repost a KeyPackage to an invitation they have since blocked.
    bob.map = bob.act(json!({"action":"join","fragment":link,"name":DISPLAY}))?;
    let delayed = bob.app.begin(&bob.map)?.unwrap();
    assert_eq!(delayed.path, "/v1/maps/join");
    bob.restart()?;
    bob.app.set_blocked(vec![alice.id()])?;
    let cancel = bob.app.begin(&bob.map)?.unwrap();
    assert_eq!(cancel.path, "/v1/maps/cancel");
    bob.finish(Some(cancel))?;
    assert_eq!(bob.view()["state"], "cancelled");
    assert_eq!(send(&delayed)?.0, 409);
    alice.sync()?;
    assert_eq!(alice.view()["requests"], json!([]));

    // An editor can likewise stop their own delayed approval. Blocking
    // leaves the underlying request for any other editor to consider.
    bob.app.set_blocked(vec![])?;
    bob.join(&link)?;
    alice.sync()?;
    let request = alice.view()["requests"][0]["request"].clone();
    let approval = json!({"action":"approve","request":request,"role":"viewer"});
    alice.act(approval.clone())?;
    let delayed = alice.staged()?;
    alice.restart()?;
    alice.app.set_blocked(vec![bob.id()])?;
    let withdraw = alice.app.begin(&alice.map)?.unwrap();
    assert_eq!(withdraw.path, "/v1/maps/withdraw");
    alice.finish(Some(withdraw))?;
    assert_eq!(send(&delayed)?.0, 409);
    assert_eq!(alice.view()["requests"], json!([]));
    assert_eq!(alice.view()["canClose"], true);
    bob.sync()?;
    assert_eq!(bob.view()["state"], "joining");

    // If the acceptance already won, recover the exact staged MLS state.
    // Blocking alone must not silently remove an admitted member.
    alice.app.set_blocked(vec![])?;
    alice.sync()?;
    alice.act(approval)?;
    let accepted = alice.staged()?;
    assert_eq!(send(&accepted)?.0, 200);
    alice.restart()?;
    alice.app.set_blocked(vec![bob.id()])?;
    let recover = alice.app.begin(&alice.map)?.unwrap();
    assert_eq!(recover.path, "/v1/maps/withdraw");
    alice.finish(Some(recover))?;
    assert_eq!(alice.view()["canClose"], true);
    assert!(
        alice.view()["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == bob.id() && m["blocked"] == true)
    );
    alice.act(add("Updated"))?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["places"], alice.view()["places"]);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn a_consumed_approval_is_retired_even_after_a_same_page_removal() -> Result<()> {
    let (mut alice, mut bob) = editors()?;
    let (_, link) = alice.invite()?;
    let mut cam = Phone::new()?;
    cam.join(&link)?;
    alice.sync()?;
    bob.sync()?;
    let request = alice.view()["requests"][0]["request"].clone();
    bob.act(json!({"action":"approve","request":request,"role":"admin"}))?;
    bob.restart()?;
    alice.act(json!({"action":"approve","request":request,"role":"viewer"}))?;
    alice.sync()?;
    cam.sync()?;
    alice.act(json!({"action":"remove","target":cam.id()}))?;
    alice.sync()?;

    let fetch = bob.app.begin(&bob.map)?.unwrap();
    let (status, body) = send(&fetch)?;
    let next = bob.app.receive(&bob.map, status, &body)?.unwrap();
    // No speculative second Welcome or snapshot, even before the service
    // could reject a redundant admission.
    assert_eq!(next.path, "/v1/maps/waiting");
    assert_eq!(bob.view()["pending"], 0);
    assert_eq!(bob.view()["requests"], json!([]));
    bob.finish(Some(next))?;
    bob.act(add("Lagoon"))?;
    bob.sync()?;
    alice.sync()?;
    assert_eq!(bob.view()["places"], alice.view()["places"]);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn concurrent_approvals_choose_one_role_and_one_epoch_even_after_restart() -> Result<()> {
    let (mut alice, mut bob, mut cam) = (Phone::new()?, Phone::new()?, Phone::new()?);
    alice.create()?;
    let (_, edit) = alice.invite()?;
    bob.join(&edit)?;
    alice.approve(&bob, "admin")?;
    bob.sync()?;
    let (_, request) = alice.invite()?;
    cam.join(&request)?;
    alice.sync()?;
    bob.sync()?;
    let pending = alice.view()["requests"][0]["request"].clone();
    assert_eq!(bob.view()["requests"][0]["request"], pending);
    alice.act(json!({"action":"approve","request":pending,"role":"viewer"}))?;
    bob.act(json!({"action":"approve","request":pending,"role":"admin"}))?;
    let winner = alice.staged()?;
    let competing = bob.staged()?;
    // Actions queued behind the losing speculative Commit must be applied
    // to the winner's new document, not to either obsolete generation.
    bob.act(add("Station"))?;
    assert_eq!(send(&winner)?.0, 200);
    assert_eq!(send(&competing)?.0, 409);
    alice.restart()?;
    bob.restart()?;
    bob.sync()?;
    alice.sync()?;
    cam.sync()?;
    assert_eq!(cam.view()["role"], "viewer");
    assert!(cam.act(add("Not allowed")).is_err());
    for device in [&alice, &bob, &cam] {
        let view = device.view();
        assert_eq!(view["requests"], json!([]));
        assert_eq!(view["members"].as_array().unwrap().len(), 3);
        assert_eq!(view["places"][0]["value"]["name"], "Station");
        assert_eq!(view["places"][0]["author"], bob.id());
    }

    // The next membership change must work on both devices, too. Two
    // editors racing to remove the same installation need only one Commit.
    for device in [&mut alice, &mut bob] {
        device.sync()?;
        device.act(json!({"action":"remove","target":cam.id()}))?;
    }
    let left = alice.staged()?;
    let right = bob.staged()?;
    bob.finish(Some(right))?;
    alice.finish(Some(left))?;
    cam.sync()?;
    assert_eq!(cam.view()["state"], "removed");
    alice.act(add("Office"))?;
    alice.sync()?;
    bob.sync()?;
    assert_eq!(bob.view()["members"].as_array().unwrap().len(), 2);
    assert_eq!(alice.view()["places"], bob.view()["places"]);
    assert_eq!(bob.view()["places"].as_array().unwrap().len(), 2);

    // An explicit new join after removal creates a new KeyPackage and
    // restores access through a fresh Welcome, including the current state.
    let (_, link) = bob.invite()?;
    cam.join(&link)?;
    alice.approve(&cam, "viewer")?;
    bob.sync()?;
    cam.sync()?;
    assert_eq!(cam.view()["role"], "viewer");
    assert_eq!(cam.view()["places"], bob.view()["places"]);
    Ok(())
}

#[test]
#[ignore = "requires CARDINAL_DELIVERY_TEST_ADDR"]
fn maps_share_an_installation_and_blocks_but_never_an_mls_session() -> Result<()> {
    let (mut alice, mut bob) = (Phone::new()?, Phone::new()?);
    let mut ids = vec![];
    let mut changes = vec![];
    for name in ["Lunch", "Dinner"] {
        alice.create()?;
        ids.push(alice.map.clone());
        let (_, link) = alice.invite()?;
        bob.join(&link)?;
        alice.approve(&bob, "admin")?;
        bob.sync()?;
        alice.sync()?;
        bob.act(add(name))?;
        bob.sync()?;
        let fetch = alice.app.begin(&alice.map)?.unwrap();
        let (code, body) = send(&fetch)?;
        assert_eq!(code, 200);
        changes.push(body);
    }
    assert_ne!(ids[0], ids[1]);
    // Equal sequence numbers, roles, sender and recipient. Neither a
    // copied ciphertext nor an entire page from the other map is valid.
    assert!(alice.app.receive(&ids[0], 200, &changes[1]).is_err());
    let first: Value = serde_json::from_slice(&changes[0])?;
    let mut second: Value = serde_json::from_slice(&changes[1])?;
    assert_eq!(first["head"], second["head"]);
    second["events"][0]["body"] = first["events"][0]["body"].clone();
    assert!(
        alice
            .app
            .receive(&ids[1], 200, &serde_json::to_vec(&second)?)
            .is_err()
    );
    alice.restart()?;
    for (id, name) in ids.iter().zip(["Lunch", "Dinner"]) {
        alice.map = id.clone();
        alice.sync()?;
        let view = alice.view();
        assert_eq!(view["places"][0]["author"], bob.id());
        assert_eq!(view["places"][0]["value"]["name"], name);
    }
    assert_eq!(alice.app.take_updates()?.len(), 2);
    alice.sync()?;
    assert!(alice.app.take_updates()?.is_empty());
    alice.app.set_blocked(vec![bob.id()])?;
    let filtered = alice.app.take_updates()?;
    assert_eq!(filtered.len(), 2);
    for view in filtered.into_values().flatten() {
        assert_eq!(view["places"], json!([]));
        assert_eq!(view["members"].as_array().unwrap().len(), 2);
    }
    alice.map = ids[0].clone();
    alice.act(json!({"action":"remove","target":bob.id()}))?;
    alice.sync()?;
    assert_eq!(
        alice.app.take_updates()?.into_keys().collect::<Vec<_>>(),
        ids[..1]
    );
    bob.map = ids[0].clone();
    bob.sync()?;
    assert_eq!(bob.view()["state"], "removed");
    bob.act(json!({"action":"forget"}))?;
    assert_eq!(bob.app.take_updates()?[&ids[0]], None);
    bob.map = ids[1].clone();
    bob.act(add("Another restaurant"))?;
    bob.sync()?;
    alice.map = ids[1].clone();
    alice.sync()?;
    assert_eq!(alice.view()["places"], json!([]));
    alice.app.set_blocked(vec![])?;
    assert_eq!(alice.view()["places"], bob.view()["places"]);
    Ok(())
}
