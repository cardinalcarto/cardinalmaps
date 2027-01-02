import { AwsClient } from "aws4fetch";
import { fingerprint } from "./identity.js";

export const limit = 16 * 1024;
const voiceLifetimeMs = 7 * 24 * 60 * 60 * 1000;
export const voiceId = /^[0-9a-f]{32}$/;
export const creatorId = /^[0-9a-f]{64}$/;

export async function bounded(message, max) {
  if (!message.body || Number(message.headers.get("Content-Length")) > max) return null;
  const reader = message.body.getReader();
  const bytes = new Uint8Array(max);
  let length = 0;
  for (;;) {
    const { value, done } = await reader.read();
    if (done) return bytes.subarray(0, length);
    if (length + value.length > max) {
      await reader.cancel();
      return null;
    }
    bytes.set(value, length);
    length += value.length;
  }
}

// Both report queues use the voices/ key prefix, even in separate buckets.
export class SharingStore {
  constructor(env, prefix) {
    const bucket = env?.[prefix + "_BUCKET"];
    const accessKeyId = env?.[prefix + "_ACCESS_KEY_ID"];
    const secretAccessKey = env?.[prefix + "_SECRET_ACCESS_KEY"];
    if (!accessKeyId || !secretAccessKey || !/^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$/.test(bucket ?? "")) {
      throw Error("Missing or invalid " + prefix + " storage configuration");
    }
    this.bucket = "https://t3.storage.dev/" + bucket + "/";
    this.client = new AwsClient({ accessKeyId, secretAccessKey, service: "s3", region: "auto" });
  }

  async request(path, method = "GET", body, headers) {
    const url = this.bucket + (path.startsWith("?") ? path : "voices/" + path);
    const signed = await this.client.sign(url, { method, body, headers, redirect: "manual" });
    return fetch(signed, { cache: "no-store" });
  }

  async get(path, max = 32768) {
    const response = await this.request(path);
    if (response.status === 404) return null;
    if (!response.ok) throw Error("Storage read failed");
    const bytes = await bounded(response, max);
    if (!bytes) throw Error("Invalid object");
    return { bytes, tag: response.headers.get("etag"), modified: response.headers.get("last-modified") };
  }

  async exists(path) {
    const result = await this.request(path, "HEAD");
    if (result.status === 404) return false;
    if (!result.ok) throw Error("Storage check failed");
    return true;
  }

  // By default writes are create-only, including replay markers.
  async put(path, bytes, tag) {
    const response = await this.request(path, "PUT", bytes,
      tag ? { "If-Match": tag } : { "If-None-Match": "*" });
    if (response.status === 412) return false;
    if (!response.ok) throw Error("Storage write failed");
    return true;
  }

  async delete(path, tag) {
    const response = await this.request(path, "DELETE", undefined, tag ? { "If-Match": tag } : {});
    if (!response.ok) throw Error("Delete failed or report changed");
  }
}

export class VoiceStore extends SharingStore {
  constructor(env) {
    super(env, "VOICE");
  }

  async voice(id) {
    // Keep the old key space. New objects wrap the original envelope and
    // authenticated publisher in a single immutable object.
    const object = await this.get("v1/" + id, limit + 1985);
    if (!object) return null;
    let { bytes } = object;
    let creator = null;
    if (bytes[0] === 2) {
      creator = await fingerprint(bytes.slice(1, 1985));
      bytes = bytes.subarray(1985);
    }
    if (bytes.length < 256 || bytes.length > limit || bytes[0] !== 1) throw Error("Invalid voice");
    // Both legacy and signed shares are immutable. S3's timestamp covers
    // existing uploads too, independently of when lifecycle cleanup runs.
    const expiresAt = Date.parse(object.modified) + voiceLifetimeMs;
    return { bytes, creator, expiresAt };
  }

  async pending(id) {
    const object = await this.get("reports/" + id, 192 * 1024);
    if (!object?.tag) throw Error("No versioned pending case for this ID");
    const data = JSON.parse(new TextDecoder().decode(object.bytes));
    if (data.id !== id || (data.creator !== null && !creatorId.test(data.creator))) throw Error("Invalid case");
    return { data, tag: object.tag };
  }

  async append(id, submission) {
    for (let i = 0; i < 4; i++) {
      const { data, tag } = await this.pending(id);
      if (data.submissions.length >= 16) return false;
      data.submissions.push(submission);
      if (await this.put("reports/" + id, JSON.stringify(data), tag)) return true;
    }
    return false;
  }

  async state(id) {
    const object = await this.get("actions/" + id);
    if (!object) return { data: { banned: false, actions: [] } };
    if (!object.tag) throw Error("Missing version");
    return { data: JSON.parse(new TextDecoder().decode(object.bytes)), tag: object.tag };
  }

  async notify(creator, kind, id, message) {
    if (!creator) return; // A legacy voice has no inbox.
    for (let i = 0; i < 5; i++) {
      const { data, tag } = await this.state(creator);
      // Sending a map warning and closing its case are separate writes.
      // Retrying a failed close must not duplicate a recent warning.
      if (kind === "map-warning" && data.actions.some(a => a.kind === kind && a.id === id)) return;
      if (kind === "ban") data.banned = true;
      if (kind === "unban") data.banned = false;
      data.actions.unshift({ at: new Date().toISOString(), kind, id, message });
      data.actions.length = Math.min(20, data.actions.length);
      if (await this.put("actions/" + creator, JSON.stringify(data), tag)) return;
    }
    throw Error("Concurrent action, retry");
  }
}
