// Local operator tool. Never import this module from the Worker or public assets.
import { readFile, writeFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { SharingStore, VoiceStore, creatorId, voiceId } from "./voice-store.js";
import { decryptVoice } from "./public/voice-format.js";
import { fingerprint } from "./identity.js";

const usage = `node moderate.js list [voices|maps]
node moderate.js show VOICE|map:CASE
node moderate.js dismiss map:CASE
node moderate.js warn map:CASE "message to member"
node moderate.js listen VOICE NEW.wav
node moderate.js dismiss|remove|ban VOICE "message to publisher"
node moderate.js warn|unban CREATOR "message to publisher"`;

async function list(store, maps) {
  const prefix = maps ? "voices/map-reports/" : "voices/reports/";
  const query = new URLSearchParams({ "list-type": "2", prefix });
  for (;;) {
    const result = await store.request("?" + query);
    if (!result.ok) throw Error("Cannot list reports");
    const xml = await result.text();
    // Our keys consist exclusively of the fixed prefix and lowercase hex.
    for (const [, entry] of xml.matchAll(/<Contents>(.*?)<\/Contents>/gs)) {
      if (maps && /<Size>0<\/Size>/.test(entry)) continue;
      const key = entry.match(/<Key>(voices\/(?:map-)?reports\/)([0-9a-f]{32})<\/Key>/);
      if (key?.[1] === prefix) console.log(maps ? "map:" + key[2] : key[2]);
    }
    if (!xml.includes("<IsTruncated>true</IsTruncated>")) return;
    const token = xml.match(/<NextContinuationToken>([^<]+)<\/NextContinuationToken>/)?.[1];
    if (!token) throw Error("Missing continuation token");
    query.set("continuation-token", token.replaceAll("&amp;", "&"));
  }
}

// Whole-map cases use the creation operation for correlation. No member
// is a warning target. Only the reporter can supply an explanation.
function validMapTarget(data) {
  if (data.target === "map") {
    if (!Object.hasOwn(data, "details")) return Object.keys(data).length === 7;
    return Object.keys(data).length === 8 && typeof data.details === "string" &&
      data.details.trim() !== "" && Buffer.byteLength(data.details) <= 4096 &&
      !/[\x00-\x09\x0b-\x1f\x7f-\x9f\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/.test(data.details);
  }
  return Object.keys(data).length === 7 && typeof data.subject === "string" && creatorId.test(data.subject);
}

// No preview, suspension or deletion of the underlying map is possible here.
async function mapCase(env, op, id, message) {
  if (!voiceId.test(id) || !["show", "warn", "dismiss"].includes(op) ||
      (op !== "warn" && message !== undefined)) throw Error(usage);
  const reports = new SharingStore(env, "MAP_REPORTS");
  const path = "map-reports/" + id;
  // 4 KiB of UTF-8 plus JSON escaping and fixed fields.
  const object = await reports.get(path, 10 * 1024);
  if (!object?.tag) throw Error("No versioned map case for this ID");
  if (!object.bytes.length) throw Error("Map case already closed");
  let data;
  try {
    data = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(object.bytes));
  } catch {
    // SyntaxError can contain fragments of the input.
    throw Error("Invalid map case");
  }
  if (data?.kind !== "map" || data.id !== id || !validMapTarget(data) ||
      typeof data.op !== "string" || !voiceId.test(data.op) ||
      typeof data.reporter !== "string" || !creatorId.test(data.reporter) ||
      !["consent", "impersonation", "offensive", "other"].includes(data.reason) ||
      !Number.isSafeInteger(data.at) || data.at <= 0 || data.at > 8640000000000000) {
    throw Error("Invalid map case");
  }
  if (op === "show") {
    console.log(JSON.stringify({ ...data, at: new Date(data.at).toISOString() }, null, 2));
    return;
  }
  if (op === "warn") {
    if (data.target === "map") throw Error("A whole-map report has no member to warn.");
    // The app reads its signed inbox from the voice Worker.
    await new VoiceStore(env).notify(data.subject, "map-warning", id, message);
  }
  // The outbox may still be retrying a successful PUT whose reply was
  // lost. Leave an empty object so a create-only retry cannot reopen
  // the case or restore the reporter's explanation.
  if (!await reports.put(path, new Uint8Array(), object.tag)) throw Error("Map case changed, retry");
}

function wav(pcm) {
  if (!pcm.length || !pcm.every(Number.isFinite)) throw Error("No valid preview");
  const out = Buffer.alloc(44 + pcm.length * 2);
  out.write("RIFF");
  out.writeUInt32LE(out.length - 8, 4);
  out.write("WAVEfmt ", 8);
  out.writeUInt32LE(16, 16);
  out.writeUInt16LE(1, 20);
  out.writeUInt16LE(1, 22);
  out.writeUInt32LE(24000, 24);
  out.writeUInt32LE(48000, 28);
  out.writeUInt16LE(2, 32);
  out.writeUInt16LE(16, 34);
  out.write("data", 36);
  out.writeUInt32LE(out.length - 44, 40);
  pcm.forEach((x, i) => out.writeInt16LE(Math.round(Math.max(-1, Math.min(1, x)) * 32767), 44 + 2*i));
  return out;
}

async function listen(report, path) {
  const voice = await decryptVoice(new Uint8Array(Buffer.from(report.envelope, "base64")), report.key);
  const { default: init, Preview } = await import("./public/vendor/speech_web.js");
  await init({ module_or_path: await readFile(new URL("./public/vendor/speech_web_bg.wasm", import.meta.url)) });
  const { modelFiles } = await import("./public/voice-model.js");
  const [model, tokenizer] = await modelFiles("https://cardinal.place");
  const preview = new Preview(model, tokenizer, voice);
  const samples = preview.speak("Turn right onto Cedar Street.");
  await writeFile(path, wav(samples), { flag: "wx", mode: 0o600 });
}

export async function moderate(env, [op, id, message, ...extra]) {
  if (extra.length) throw Error(usage);
  if (op === "list") {
    if (message !== undefined || ![undefined, "voices", "maps"].includes(id)) throw Error(usage);
    // Validate both configurations before printing a combined queue.
    const reports = id === "voices" ? null : new SharingStore(env, "MAP_REPORTS");
    if (id !== "maps") await list(new VoiceStore(env), false);
    if (reports) await list(reports, true);
    return;
  }
  const map = id?.startsWith("map:");
  if (op === "listen") {
    if (!message?.endsWith(".wav")) throw Error(usage);
  } else if (op !== "show" && !(map && op === "dismiss") &&
      (!message?.trim() || Buffer.byteLength(JSON.stringify(message)) > 402 ||
      /[\x00-\x1f\x7f]/.test(message))) throw Error(usage);
  if (map) return mapCase(env, op, id.slice(4), message);
  const store = new VoiceStore(env);
  if (["warn", "unban"].includes(op) && creatorId.test(id)) return store.notify(id, op, null, message);
  if (!voiceId.test(id)) throw Error(usage);
  const path = "reports/" + id;
  const pending = await store.pending(id);
  const { data: report } = pending;
  const { creator } = report;
  if (op === "show") {
    const submissions = [];
    for (const { reporter, reason, at, details } of report.submissions) {
      if (reporter && await fingerprint(Buffer.from(reporter.publicKey, "base64")) !== reporter.id) {
        throw Error("Invalid reporter");
      }
      submissions.push({ reporter: reporter?.id ?? "web", reason, at, details });
    }
    // JSON escapes ANSI escapes and newlines. Escape C1 and bidi controls
    // as well. Never echo the voice key or pass report text to a shell.
    console.log(JSON.stringify({ id, creator, submissions }, null, 2)
      .replace(/[\x7f-\x9f\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/g,
        c => "\\u" + c.charCodeAt(0).toString(16).padStart(4, "0")));
    return;
  }
  if (op === "listen") return listen(report, message);
  if (!["dismiss", "remove", "ban"].includes(op)) throw Error(usage);
  if (op === "ban" && !creator) throw Error("Legacy link has no publisher. Use remove.");
  // Never resurrect a deleted voice. Leave suspension in place on failure.
  if (op !== "dismiss") await store.delete("v1/" + id);
  await store.notify(creator, op, id, message);
  await store.delete(path, pending.tag);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    if (!process.argv[2]) throw Error(usage);
    await moderate(process.env, process.argv.slice(2));
  } catch (error) {
    console.error(error.message || "Review failed");
    process.exitCode = 1;
  }
}
