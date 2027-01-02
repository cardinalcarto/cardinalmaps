import test from "node:test";
import assert from "node:assert/strict";
import { sign } from "./signing.fixture.js";
import { moderate } from "./moderate.js";
import { SharingStore, VoiceStore } from "./voice-store.js";
import worker from "./worker.js";

const origin = "https://cardinal.place";
const env = {
  VOICE_BUCKET: "test", VOICE_ACCESS_KEY_ID: "test-id", VOICE_SECRET_ACCESS_KEY: "test-secret",
  VOICE_UPLOADS: { limit: async () => ({ success: true }) },
};
const mapEnv = {
  MAP_REPORTS_BUCKET: "map-cases", MAP_REPORTS_ACCESS_KEY_ID: "map-id", MAP_REPORTS_SECRET_ACCESS_KEY: "map-secret",
};
const operator = { ...env, ...mapEnv };
const reports = new SharingStore(mapEnv, "MAP_REPORTS");
const store = new VoiceStore(env);
const utf8 = new TextEncoder();

function storage(t, mapData = new Map()) {
  const voiceData = new Map();
  t.mock.method(globalThis, "fetch", async req => {
    assert.equal(req.redirect, "manual");
    assert.equal(req.headers.has("cookie"), false);
    assert.equal(req.headers.has("origin"), false);
    const url = new URL(req.url);
    const maps = url.pathname.startsWith("/map-cases/");
    const bucket = maps ? "map-cases" : "test";
    const data = maps ? mapData : voiceData;
    assert.equal(url.origin, "https://t3.storage.dev");
    assert.match(req.headers.get("authorization"), maps
      ? /^AWS4-HMAC-SHA256 Credential=map-id\// : /^AWS4-HMAC-SHA256 Credential=test-id\//);
    if (url.searchParams.get("list-type") === "2") {
      const prefix = url.searchParams.get("prefix");
      assert.equal(url.pathname, "/" + bucket + "/");
      assert.equal(prefix, maps ? "voices/map-reports/" : "voices/reports/");
      const entries = [...data.entries()].filter(([key]) => ("voices/" + key).startsWith(prefix));
      return new Response("<ListBucketResult>" + entries.map(([key, item]) =>
        `<Contents><Key>voices/${key}</Key><Size>${item.value.length}</Size></Contents>`).join("") +
        "<IsTruncated>false</IsTruncated></ListBucketResult>");
    }
    const root = "/" + bucket + "/voices/";
    assert.ok(url.pathname.startsWith(root));
    const key = url.pathname.slice(root.length);
    assert.equal(key.startsWith("map-reports/"), maps);
    const old = data.get(key);
    if (req.headers.has("if-none-match") && old ||
        req.headers.has("if-match") && old?.tag !== req.headers.get("if-match")) return new Response(null, { status: 412 });
    if (req.method === "PUT") {
      data.set(key, {
        value: new Uint8Array(await req.arrayBuffer()), tag: crypto.randomUUID(),
        modified: new Date(Date.now()).toUTCString(),
      });
      return new Response();
    }
    if (req.method === "DELETE") {
      data.delete(key);
      return new Response(null, { status: 204 });
    }
    if (!old) return new Response(null, { status: 404 });
    const headers = new Headers({ etag: old.tag, "x-amz-id": "private" });
    if (old.modified) headers.set("last-modified", old.modified);
    return new Response(req.method === "HEAD" ? null : old.value, { headers });
  });
  return voiceData;
}

async function voice(plain = new Uint8Array(16384 - 29)) {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  const key = await crypto.subtle.importKey("raw", bytes, "AES-GCM", false, ["encrypt"]);
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const encrypted = await crypto.subtle.encrypt({
    name: "AES-GCM", iv, additionalData: utf8.encode("cardinal.place/voice/v1"),
  }, key, plain);
  return { payload: Uint8Array.from([1, ...iv, ...new Uint8Array(encrypted)]), key: Buffer.from(bytes).toString("base64url") };
}

const get = suffix => worker.fetch(new Request(origin + "/api/voices/" + suffix), env);
function post(suffix, payload = [], seed = 1, signed = true) {
  const path = "/api/voices" + suffix;
  return worker.fetch(new Request(origin + path, {
    method: "POST", body: signed ? sign(path, payload, seed) : payload,
    headers: { "Content-Type": "application/octet-stream", ...(!signed && { Origin: origin }) },
  }), env);
}
const report = (id, key, web = false, details = "") => post("/" + id + (web ? "/web-report" : "/report"),
  utf8.encode(JSON.stringify({ key, reason: "consent", details })), 3, !web);
const remove = ids => post("/delete", utf8.encode(JSON.stringify(ids)));
const actions = async seed => (await post("/actions", [], seed)).json();
async function upload(payload, seed) {
  const result = await post("", payload, seed);
  assert.equal(result.status, 201);
  return (await result.json()).id;
}

test("queue selection never silently falls back to another bucket", async t => {
  storage(t);
  await assert.rejects(moderate(env, ["list"]), /MAP_REPORTS storage configuration/);
  await assert.rejects(moderate({ ...operator, MAP_REPORTS_ACCESS_KEY_ID: "" }, ["list"]), /MAP_REPORTS/);
  await moderate(env, ["list", "voices"]);
  await moderate(mapEnv, ["list", "maps"]);
});

test("shared map cases reuse the moderation inbox and never suspend or delete content", async t => {
  const data = new Map();
  const voices = storage(t, data);
  const { payload, key } = await voice();
  const id = await upload(payload);
  const subject = (await get(id)).headers.get("x-voice-creator");
  const record = {
    kind: "map", id, op: "3".repeat(32), reporter: "4".repeat(64), subject,
    reason: "impersonation", at: Date.now(),
  };
  const path = "map-reports/" + id;
  const typed = "map:" + id;
  // Use the same hex ID as a real voice to catch any namespace mistakes.
  await reports.put(path, JSON.stringify(record));
  assert.equal((await get(id)).status, 200);
  assert.deepEqual((await actions(1)).actions, []);
  const print = t.mock.method(console, "log", () => {});
  await moderate(operator, ["list"]);
  assert.equal(print.mock.calls[0].arguments[0], typed);
  await moderate(mapEnv, ["show", typed]);
  assert.deepEqual(JSON.parse(print.mock.calls[1].arguments[0]),
    { ...record, at: new Date(record.at).toISOString() });
  for (const args of [["listen", "test.wav"], ["ban", "Ban"], ["remove", "Remove"], ["warn", ""]]) {
    await assert.rejects(moderate(operator, [args[0], typed, args[1]]));
  }
  await moderate(mapEnv, ["dismiss", typed]);
  assert.equal(data.get(path).value.length, 0);
  // The service can retry an upload after a lost acknowledgement.
  assert.equal(await reports.put(path, JSON.stringify(record)), false);
  const count = print.mock.calls.length;
  await moderate(operator, ["list"]);
  assert.equal(print.mock.calls.length, count);
  await assert.rejects(moderate(mapEnv, ["show", typed]), /closed/);
  assert.deepEqual((await actions(1)).actions, []);
  const warnId = "6".repeat(32);
  const warnPath = "map-reports/" + warnId;
  const warn = ["warn", "map:" + warnId, "Warning"];
  await reports.put(warnPath, JSON.stringify({ ...record, id: warnId }));
  await assert.rejects(moderate(mapEnv, warn), /VOICE storage configuration/);
  assert.ok(data.get(warnPath).value.length);
  const put = SharingStore.prototype.put;
  const failClose = t.mock.method(SharingStore.prototype, "put", function (key, bytes, tag) {
    return put.call(this, key, bytes, key === warnPath ? "stale" : tag);
  });
  await assert.rejects(moderate(operator, warn), /changed/);
  failClose.mock.restore();
  await moderate(operator, warn);
  assert.equal(data.get(warnPath).value.length, 0);
  const inbox = await actions(1);
  assert.equal(inbox.banned, false);
  assert.equal(inbox.actions.length, 1);
  assert.equal(inbox.actions[0].kind, "map-warning");
  assert.equal(inbox.actions[0].message, "Warning");
  assert.equal(JSON.stringify(inbox).includes(record.reporter), false);
  assert.equal((await get(id)).status, 200);
  assert.equal((await report(id, key)).status, 204);
  const open = "7".repeat(32);
  await reports.put("map-reports/" + open, JSON.stringify({ ...record, id: open }));
  await moderate(operator, ["list"]);
  assert.deepEqual(print.mock.calls.slice(-2).map(call => call.arguments[0]), [id, "map:" + open]);
  await moderate(operator, ["dismiss", "map:" + open]);
  assert.ok(voices.has("reports/" + id));
  print.mock.restore();
});

test("a whole-map case only reveals volunteered text on explicit review, with no member to warn", async t => {
  const data = new Map();
  storage(t, data);
  const id = "1".repeat(32);
  const record = {
    kind: "map", target: "map", id, op: "2".repeat(32), reporter: "4".repeat(64),
    reason: "other", at: Date.now(),
  };
  const path = "map-reports/" + id;
  const typed = "map:" + id;
  const print = t.mock.method(console, "log", () => {});
  for (const item of [record, { ...record, details: "This was uninvited.\n" + "🌻".repeat(900) }]) {
    await reports.put(path, JSON.stringify(item));
    await moderate(operator, ["list"]);
    assert.equal(print.mock.calls.at(-1).arguments[0], typed);
    await moderate(mapEnv, ["show", typed]);
    assert.deepEqual(JSON.parse(print.mock.calls.at(-1).arguments[0]),
      { ...item, at: new Date(item.at).toISOString() });
    await assert.rejects(moderate(operator, ["warn", typed, "Warning"]), /no member to warn/);
    assert.ok(data.has(path));
    assert.equal(data.size, 1);
    await moderate(mapEnv, ["dismiss", typed]);
    assert.equal(data.get(path).value.length, 0);
    assert.equal(await reports.put(path, JSON.stringify(item)), false);
    data.clear(); // Reuse the same fixture ID for the next independent case.
  }
  const count = print.mock.calls.length;
  for (const bad of [
    { subject: "5".repeat(64) }, { details: null }, { details: "" }, { details: "a".repeat(4097) },
    { details: "untrusted\u202etext" }, { details: "\x1b[31m" }, { key: "private" },
    { body: "content" }, { details: "valid", subject: "5".repeat(64) },
  ]) {
    await reports.put(path, JSON.stringify({ ...record, ...bad }));
    await assert.rejects(moderate(mapEnv, ["show", typed]), /Invalid map case/);
    await assert.rejects(moderate(operator, ["warn", typed, "Warning"]), /Invalid map case/);
    assert.equal(data.size, 1);
    await reports.delete(path);
  }
  assert.equal(print.mock.calls.length, count);
});

test("a malformed map case cannot disclose extra fields or target an arbitrary inbox", async t => {
  const data = new Map();
  storage(t, data);
  const id = "3".repeat(32);
  const record = {
    kind: "map", id, op: "2".repeat(32), reporter: "4".repeat(64), subject: "5".repeat(64),
    reason: "other", at: Date.now(),
  };
  const print = t.mock.method(console, "log", () => {});
  for (const bad of [
    { key: "private" }, { details: "private" }, { map: id }, { kind: "voice" },
    { reason: "private" }, { subject: [record.subject] }, { id: "1".repeat(32) },
    { at: -1 }, { op: "../other" },
  ]) {
    const path = "map-reports/" + id;
    await reports.put(path, JSON.stringify({ ...record, ...bad }));
    await assert.rejects(moderate(operator, ["show", "map:" + id]), /Invalid map case/);
    await assert.rejects(moderate(operator, ["warn", "map:" + id, "Warning"]), /Invalid map case/);
    assert.equal(data.size, 1);
    await reports.delete(path);
  }
  assert.equal(print.mock.calls.length, 0);
  print.mock.restore();
});

test("signed reports suspend, dismiss restores, ban disables other links, notices are private", async t => {
  storage(t);
  const { payload, key } = await voice();
  const id = await upload(payload);
  const second = await upload(payload);
  const opened = await get(id + "/identified");
  const creator = opened.headers.get("x-voice-creator");
  assert.match(creator, /^[a-f0-9]{64}$/);
  assert.equal(opened.headers.has("x-amz-id"), false);
  assert.match(opened.headers.get("cache-control"), /no-store/);
  assert.deepEqual(new Uint8Array(await opened.arrayBuffer()), payload);
  assert.equal((await report(id, "A".repeat(43))).status, 400);
  assert.equal((await get(id)).status, 200);
  assert.equal((await post("/" + id + "/report", [], 1, false)).status, 401);
  assert.equal((await report(id, key, false, "a".repeat(1001))).status, 400);
  assert.equal((await report(id, key, false, "This is me.\n\x1b[2J\u202e")).status, 204);
  assert.equal((await report(id, key, true)).status, 204);
  const { data: pending } = await store.pending(id);
  assert.equal(pending.key, key);
  assert.equal(Buffer.from(pending.submissions[0].reporter.publicKey, "base64").length, 1984);
  assert.notEqual(pending.submissions[0].reporter.id, creator);
  assert.equal(pending.submissions[1].details, "");
  assert.equal(pending.submissions[1].reporter, null);
  const print = t.mock.method(console, "log", () => {});
  await moderate(env, ["show", id]);
  const text = print.mock.calls[0].arguments[0];
  assert.ok(text.includes("This is me."));
  assert.ok(!text.includes(key) && !/[\x1b\u202e]/.test(text));
  print.mock.restore();
  assert.equal((await get(id)).status, 410);
  assert.equal((await post("/actions", [], 1, false)).status, 401);
  assert.deepEqual((await actions(3)).actions, []);
  assert.equal((await actions(1)).actions[0].kind, "suspended");
  await moderate(env, ["dismiss", id, "Cleared"]);
  assert.equal((await get(id)).status, 200);
  assert.equal((await report(id, key, true)).status, 204);
  await moderate(env, ["ban", id, "No consent"]);
  assert.equal((await get(id)).status, 404);
  assert.equal((await get(second)).status, 410);
  assert.equal((await post("", payload)).status, 403);
  assert.equal((await actions(1)).actions[0].message, "No consent");
  await moderate(env, ["unban", creator, "Appeal accepted"]);
  assert.equal((await get(second)).status, 200);
});

test("individual and batch deletion check ownership first and never undo a report", async t => {
  storage(t);
  const { payload, key } = await voice();
  const id = await upload(payload);
  const second = await upload(payload);
  const other = await upload(payload, 3);
  assert.equal((await remove([id, other])).status, 403);
  assert.equal((await get(id)).status, 200);
  await report(id, key);
  assert.equal((await remove([id, second])).status, 204);
  assert.ok(await store.get("reports/" + id));
  await moderate(env, ["dismiss", id, "OK"]);
  assert.equal((await get(id)).status, 404);
  assert.equal((await get(second)).status, 404);
  assert.equal((await remove([id])).status, 204);
  assert.equal((await get(other)).status, 200);
});

test("signed and legacy links expire at seven days even before lifecycle cleanup", async t => {
  const data = storage(t);
  const start = Date.UTC(2026, 0, 1);
  let now = start;
  t.mock.method(Date, "now", () => now);
  const { payload, key } = await voice(new Uint8Array(16352));
  const id = await upload(payload);
  const legacyUpload = await legacyPost(payload);
  assert.equal(legacyUpload.status, 201);
  const { id: legacy } = await legacyUpload.json();
  now = start + 168 * 3600000 - 1;
  assert.equal((await get(id + "/identified")).status, 200);
  assert.equal((await get(legacy)).status, 200);
  assert.equal((await report(id, key)).status, 204);
  now++;
  assert.equal((await get(legacy)).status, 410);
  assert.equal((await report(legacy, key, true)).status, 410);
  assert.equal((await report(id, key)).status, 410);
  assert.equal((await store.pending(id)).data.submissions.length, 1);
  await moderate(env, ["dismiss", id, "Cleared"]);
  assert.equal((await get(id)).status, 410);
  assert.equal((await get(id + "/identified")).status, 410);
  assert.ok(data.has("v1/" + id));
  assert.equal((await remove([id])).status, 204);
  assert.equal((await get(id)).status, 404);
});

test("unknown upload time prevents access but still allows owner deletion", async t => {
  const data = storage(t);
  const { payload, key } = await voice();
  const id = await upload(payload);
  for (const modified of [null, "bad date"]) {
    data.get("v1/" + id).modified = modified;
    assert.equal((await get(id)).status, 502);
    assert.equal((await report(id, key)).status, 502);
  }
  assert.equal((await remove([id])).status, 204);
});

test("old links work outside identified-only clients, remain reportable and cannot be claimed", async t => {
  storage(t);
  const id = "1".repeat(32);
  const { payload, key } = await voice();
  await store.put("v1/" + id, payload);
  assert.equal((await get(id)).status, 200);
  assert.equal((await get(id + "/identified")).status, 410);
  assert.equal((await remove([id])).status, 403);
  assert.equal((await report(id, key, true)).status, 204);
  assert.equal((await get(id)).status, 410);
  await moderate(env, ["remove", id, "Unauthorized"]);
  assert.equal((await get(id)).status, 404);
});

const grace = { ...env, LEGACY_VOICE_UPLOADS_UNTIL: "2027-01-01T00:00:00Z" };
function legacyPost(body, { agent = "Cardinal/0.7.0+12", suffix = "", bindings = grace, headers } = {}) {
  return worker.fetch(new Request(origin + "/api/voices" + suffix, {
    method: "POST", body,
    headers: { "Content-Type": "application/octet-stream", "User-Agent": agent, ...headers },
  }), bindings);
}

test("0.7.0 can share during the grace period without gaining an identified publisher", async t => {
  const data = storage(t);
  let now = Date.parse(grace.LEGACY_VOICE_UPLOADS_UNTIL) - 1;
  t.mock.method(Date, "now", () => now);
  // 0.7.0 encrypts a safetensors file padded to a multiple of eight bytes.
  const { payload, key } = await voice(new Uint8Array(16352));
  const result = await legacyPost(payload);
  assert.equal(result.status, 201);
  const { id, namedLinks } = await result.json();
  assert.match(id, /^[0-9a-f]{32}$/);
  assert.equal(namedLinks, undefined);
  assert.deepEqual(data.get("v1/" + id).value, payload);
  for (const agent of ["Cardinal/0.7.0", "Cardinal/0.7.0+3012"]) {
    assert.equal((await legacyPost(payload, { agent })).status, 201);
  }
  now++;
  assert.equal((await legacyPost(payload)).status, 401);
  const opened = await get(id);
  assert.equal(opened.status, 200);
  assert.equal(opened.headers.has("x-voice-creator"), false);
  assert.deepEqual(new Uint8Array(await opened.arrayBuffer()), payload);
  assert.equal((await get(id + "/identified")).status, 410);
  assert.equal((await remove([id])).status, 403);
  assert.equal((await report(id, key)).status, 204);
  assert.equal((await get(id)).status, 410);
});

test("0.7.0 compatibility is limited to native v1 uploads and keeps the usual limits", async t => {
  const data = storage(t);
  t.mock.method(Date, "now", () => Date.parse(grace.LEGACY_VOICE_UPLOADS_UNTIL) - 1);
  const { payload } = await voice(new Uint8Array(512));
  for (const agent of ["", "Cardinal/0.7.1+13", "Cardinal/0.7.00", "Cardinal/0.7.0+12 extra"]) {
    assert.equal((await legacyPost(payload, { agent })).status, 401);
  }
  for (const suffix of ["/actions", "/delete", "/" + "a".repeat(32) + "/report"]) {
    assert.equal((await legacyPost(payload, { suffix })).status, 401);
  }
  assert.equal((await legacyPost(payload, { bindings: env })).status, 401);
  assert.equal((await legacyPost(payload, { bindings: { ...env, LEGACY_VOICE_UPLOADS_UNTIL: "invalid" } })).status, 401);
  assert.equal((await legacyPost(payload, { headers: { Origin: origin } })).status, 401);
  assert.equal((await legacyPost(payload, { headers: { "Content-Encoding": "gzip" } })).status, 415);
  assert.equal((await legacyPost(payload, { bindings: {
    ...grace, VOICE_UPLOADS: { limit: async () => ({ success: false }) },
  } })).status, 429);
  assert.equal((await legacyPost(payload.subarray(0, 253))).status, 400);
  assert.equal((await legacyPost((await voice(new Uint8Array(16360))).payload)).status, 413);
  assert.equal((await legacyPost(payload.subarray(0, 512))).status, 401);
  assert.equal((await legacyPost(payload.slice().fill(2, 0, 1))).status, 401);
  assert.equal(data.size, 0);
});

test("signed requests from a 0.7.0 build still authenticate and reject replay", async t => {
  storage(t);
  t.mock.method(Date, "now", () => Date.parse(grace.LEGACY_VOICE_UPLOADS_UNTIL) - 1);
  const { payload } = await voice(new Uint8Array(512));
  const signed = sign("/api/voices", payload);
  const result = await legacyPost(signed);
  assert.equal(result.status, 201);
  const { id } = await result.json();
  assert.equal((await get(id + "/identified")).status, 200);
  assert.equal((await legacyPost(signed)).status, 401);
  signed[0] = 1; // A public key can start with the v1 envelope marker.
  assert.equal((await legacyPost(signed)).status, 401);
});
