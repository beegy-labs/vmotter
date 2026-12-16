const encoder = new TextEncoder();
const decoder = new TextDecoder();
const keyTypes = ['ssh-ed25519', 'ssh-rsa'];
const openSshMagic = 'openssh-key-v1\0';

function decodeBase64(value) {
  return Uint8Array.from(atob(value), (character) => character.charCodeAt(0));
}

function readSshField(bytes, offset) {
  if (offset + 4 > bytes.length) throw new Error('Truncated SSH key field');
  const length = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(offset);
  const end = offset + 4 + length;
  if (end > bytes.length) throw new Error('Truncated SSH key field');
  return { value: bytes.subarray(offset + 4, end), end };
}

function publicLine(blob) {
  const type = decoder.decode(readSshField(blob, 0).value);
  if (!keyTypes.includes(type) || blob.length > 1059) throw new Error('Unsupported SSH key type');
  return `${type} ${btoa(String.fromCharCode(...blob))}`;
}

export function normalizePublicKey(text) {
  const [type, encoded] = text.trim().split(/\s+/, 2);
  if (!keyTypes.includes(type) || !encoded || encoded.length > 1412) {
    throw new Error('Expected an OpenSSH public key');
  }
  const normalized = publicLine(decodeBase64(encoded));
  if (!normalized.startsWith(type + ' ')) throw new Error('SSH key type mismatch');
  return normalized;
}

function openSshPublicKey(bytes) {
  if (decoder.decode(bytes.subarray(0, openSshMagic.length)) !== openSshMagic) {
    throw new Error('Invalid OpenSSH key header');
  }
  // Cipher, KDF name, and KDF options precede the unencrypted public key.
  let offset = openSshMagic.length;
  for (let i = 0; i < 3; i++) offset = readSshField(bytes, offset).end;
  if (offset + 4 > bytes.length || new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(offset) !== 1) {
    throw new Error('Expected one OpenSSH public key');
  }
  return publicLine(readSshField(bytes, offset + 4).value);
}

function readDer(bytes, offset, tag) {
  if (offset + 2 > bytes.length || bytes[offset] !== tag) throw new Error('Invalid PEM key');
  let length = bytes[offset + 1];
  let start = offset + 2;
  if (length & 0x80) {
    const lengthBytes = length & 0x7f;
    if (!lengthBytes || lengthBytes > 3 || start + lengthBytes > bytes.length) throw new Error('Invalid PEM length');
    length = 0;
    for (let i = 0; i < lengthBytes; i++) length = length * 256 + bytes[start++];
  }
  const end = start + length;
  if (end > bytes.length) throw new Error('Truncated PEM key');
  return { value: bytes.subarray(start, end), end };
}

function rsaPublicKey(bytes, privateKey) {
  const sequence = readDer(bytes, 0, 0x30);
  if (sequence.end !== bytes.length) throw new Error('Unexpected PEM data');
  const body = sequence.value;
  // PKCS#1 private keys start with a version, then the two public integers.
  const offset = privateKey ? readDer(body, 0, 0x02).end : 0;
  const modulus = readDer(body, offset, 0x02);
  const exponent = readDer(body, modulus.end, 0x02);
  return sshPublicKey('ssh-rsa', [exponent.value, modulus.value]);
}

function sshPublicKey(type, fields) {
  const parts = [encoder.encode(type), ...fields];
  const blob = new Uint8Array(parts.reduce((size, part) => size + 4 + part.length, 0));
  const size = new DataView(blob.buffer);
  let offset = 0;
  for (const part of parts) {
    size.setUint32(offset, part.length);
    blob.set(part, offset + 4);
    offset += 4 + part.length;
  }
  return publicLine(blob);
}

function jwkInteger(value) {
  const bytes = decodeBase64(value.replace(/-/g, '+').replace(/_/g, '/'));
  if (!(bytes[0] & 0x80)) return bytes;
  const padded = new Uint8Array(bytes.length + 1);
  padded.set(bytes, 1);
  return padded;
}

async function standardPemPublicKey(bytes, privateKey) {
  const format = privateKey ? 'pkcs8' : 'spki';
  const usage = [privateKey ? 'sign' : 'verify'];
  for (const algorithm of [{ name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256' }, { name: 'Ed25519' }]) {
    let jwk;
    try {
      const key = await crypto.subtle.importKey(format, bytes, algorithm, true, usage);
      jwk = await crypto.subtle.exportKey('jwk', key);
    } catch {
      continue;
    }
    if (jwk.kty === 'RSA') return sshPublicKey('ssh-rsa', [jwkInteger(jwk.e), jwkInteger(jwk.n)]);
    if (jwk.crv === 'Ed25519') {
      return sshPublicKey('ssh-ed25519', [decodeBase64(jwk.x.replace(/-/g, '+').replace(/_/g, '/'))]);
    }
  }
  throw new Error('Unsupported PEM key');
}

export async function publicKeyFromText(text) {
  const pem = text.trim().match(/^-----BEGIN ([A-Z0-9 ]+)-----\s+([A-Za-z0-9+/=\s]+?)-----END \1-----$/);
  if (!pem) return normalizePublicKey(text);
  const [, type, encoded] = pem;
  const bytes = decodeBase64(encoded);
  switch (type) {
    case 'OPENSSH PRIVATE KEY': return openSshPublicKey(bytes);
    case 'RSA PRIVATE KEY': return rsaPublicKey(bytes, true);
    case 'RSA PUBLIC KEY': return rsaPublicKey(bytes, false);
    case 'PRIVATE KEY': return standardPemPublicKey(bytes, true);
    case 'PUBLIC KEY': return standardPemPublicKey(bytes, false);
    default: throw new Error('Unsupported PEM key');
  }
}
