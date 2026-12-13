// The controller token is kept in this origin's localStorage so that a reload
// can re-authenticate without the #token= fragment. The raw token is never
// sent again: the browser proves knowledge of it with an HMAC (see
// docs/web-remote-control.md, "Persistent browser credential").
const STORAGE_KEY = "lethetic.controller-token";

export function loadStoredToken(): string | null {
  try {
    const value = globalThis.localStorage.getItem(STORAGE_KEY);
    return value !== null && value.length > 0 ? value : null;
  } catch {
    return null;
  }
}

export function saveStoredToken(token: string): void {
  try {
    globalThis.localStorage.setItem(STORAGE_KEY, token);
  } catch {
    // Storage may be unavailable (private mode); the fragment flow still works.
  }
}

export function clearStoredToken(): void {
  try {
    globalThis.localStorage.removeItem(STORAGE_KEY);
  } catch {
    // ignore
  }
}

function toHex(bytes: ArrayBuffer): string {
  return Array.from(new Uint8Array(bytes), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

function randomSalt(): string {
  const bytes = new Uint8Array(16);
  globalThis.crypto.getRandomValues(bytes);
  return toHex(bytes.buffer);
}

/** JSON body for POST /auth: an HMAC proof, or null when WebCrypto is unavailable. */
export async function buildProofBody(token: string): Promise<string | null> {
  const subtle = globalThis.crypto?.subtle;
  if (subtle === undefined) {
    return null;
  }
  const salt = randomSalt();
  const time = Math.floor(Date.now() / 1000);
  const encoder = new TextEncoder();
  const key = await subtle.importKey(
    "raw",
    encoder.encode(token),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const message = `${salt}.${time}.${globalThis.location.origin}`;
  const mac = await subtle.sign("HMAC", key, encoder.encode(message));
  return JSON.stringify({ proof: { salt, time, hmac: toHex(mac) } });
}
