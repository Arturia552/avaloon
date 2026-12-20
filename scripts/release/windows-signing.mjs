import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { readFile, writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { parseFlagArgs, parseVersion, readReleaseNotesFile } from './release.mjs';

function normalizePem(pem) {
  const text = String(pem ?? '').trim();
  if (!text) throw new Error('Empty Windows update private key');
  return text.includes('\n') ? text : text.replace(/\\n/g, '\n');
}

export async function loadPrivateKeyPem(env = process.env) {
  if (env.WINDOWS_UPDATE_PRIVATE_KEY?.trim()) return normalizePem(env.WINDOWS_UPDATE_PRIVATE_KEY);
  if (env.WINDOWS_UPDATE_PRIVATE_KEY_FILE?.trim()) {
    return normalizePem(await readFile(env.WINDOWS_UPDATE_PRIVATE_KEY_FILE, 'utf8'));
  }
  throw new Error('Missing WINDOWS_UPDATE_PRIVATE_KEY or WINDOWS_UPDATE_PRIVATE_KEY_FILE');
}

export function derivePublicKeyHex(pem) {
  const key = createPrivateKey(normalizePem(pem));
  if (key.asymmetricKeyType !== 'ed25519') throw new Error('Expected an Ed25519 update key');
  const publicKey = createPublicKey(key);
  return Buffer.from(publicKey.export({ format: 'jwk' }).x, 'base64url').toString('hex');
}

export async function installerHash(path) {
  const hash = createHash('sha256');
  for await (const bytes of createReadStream(path)) hash.update(bytes);
  return hash.digest('hex');
}

export function recordDigest(version, sha256, notes) {
  return createHash('sha256')
    .update(['workbench/1', 'windows-update/v1', version, sha256, notes].join('\n'))
    .digest();
}

export async function keygen(outputPath) {
  if (!outputPath) throw new Error('Usage: node scripts/release/windows-signing.mjs keygen <private-key-file>');
  const { privateKey, publicKey } = generateKeyPairSync('ed25519');
  await writeFile(outputPath, privateKey.export({ format: 'pem', type: 'pkcs8' }), { flag: 'wx', mode: 0o600 });
  return Buffer.from(publicKey.export({ format: 'jwk' }).x, 'base64url').toString('hex');
}

export async function signWindowsUpdate(path, version, notes, pem) {
  parseVersion(version);
  if (typeof notes !== 'string' || !notes.trim()) {
    throw new Error('Missing Windows release notes');
  }
  const key = createPrivateKey(normalizePem(pem));
  if (key.asymmetricKeyType !== 'ed25519') throw new Error('Expected an Ed25519 update key');
  const sha256 = await installerHash(path);
  const digest = recordDigest(version, sha256, notes);
  const signature = sign(null, digest, key).toString('hex');
  const signatureFile = `${path}.sig`;
  await writeFile(signatureFile, signature, 'utf8');
  return { sha256, signature, signatureFile };
}

export async function verifyWindowsUpdate(path, version, notes, publicHex) {
  parseVersion(version);
  if (typeof notes !== 'string' || !notes.trim()) {
    throw new Error('Missing Windows release notes');
  }
  if (typeof publicHex !== 'string' || !/^[0-9a-f]{64}$/.test(publicHex)) {
    throw new Error('Invalid Windows update public key');
  }
  const x = Buffer.from(publicHex, 'hex').toString('base64url');
  const key = createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x }, format: 'jwk' });
  const sha256 = await installerHash(path);
  const signature = (await readFile(`${path}.sig`, 'utf8')).trim();
  if (!/^[0-9a-f]{128}$/.test(signature)
      || !verify(null, recordDigest(version, sha256, notes), key, Buffer.from(signature, 'hex'))) {
    throw new Error('Invalid Windows update signature');
  }
  return { sha256, signature };
}

async function runCli(argv) {
  const [command, ...rest] = argv;
  if (command === 'keygen') {
    if (rest.length !== 1) {
      throw new Error('Usage: node scripts/release/windows-signing.mjs keygen <private-key-file>');
    }
    console.log(await keygen(rest[0]));
    return;
  }

  if (command === 'pubkey') {
    if (rest.length > 1) {
      throw new Error('Usage: node scripts/release/windows-signing.mjs pubkey [private-key-file]');
    }
    const pem = rest[0] ? await readFile(rest[0], 'utf8') : await loadPrivateKeyPem();
    console.log(derivePublicKeyHex(pem));
    return;
  }

  if (command === 'sign') {
    const { flags, positionals } = parseFlagArgs(rest, ['installer', 'version', 'notes-file']);
    if (positionals.length || !flags.installer || !flags.version || !flags['notes-file']) {
      throw new Error('Usage: node scripts/release/windows-signing.mjs sign --installer <path> --version <ver> --notes-file <path>');
    }
    const notes = await readReleaseNotesFile(flags['notes-file']);
    const pem = await loadPrivateKeyPem(process.env);
    const publicKey = derivePublicKeyHex(pem);
    const configuredPublicKey = process.env.WINDOWS_UPDATE_PUBLIC_KEY?.trim();
    if (configuredPublicKey && configuredPublicKey !== publicKey) {
      throw new Error('WINDOWS_UPDATE_PUBLIC_KEY does not match the configured Ed25519 private key');
    }
    const installer = resolve(flags.installer);
    const result = await signWindowsUpdate(installer, flags.version, notes, pem);
    console.log(JSON.stringify({
      installer,
      signatureFile: result.signatureFile,
      version: flags.version,
      sha256: result.sha256,
      signature: result.signature,
      publicKey,
    }, null, 2));
    return;
  }

  if (command === 'verify') {
    const { flags, positionals } = parseFlagArgs(rest, ['installer', 'version', 'notes-file', 'public-key']);
    if (positionals.length || !flags.installer || !flags.version || !flags['notes-file']) {
      throw new Error('Usage: node scripts/release/windows-signing.mjs verify --installer <path> --version <ver> --notes-file <path> [--public-key <hex>]');
    }
    const publicKey = (flags['public-key'] || process.env.WINDOWS_UPDATE_PUBLIC_KEY || '').trim();
    if (!publicKey) {
      throw new Error('Missing Windows update public key (--public-key or WINDOWS_UPDATE_PUBLIC_KEY)');
    }
    const notes = await readReleaseNotesFile(flags['notes-file']);
    const installer = resolve(flags.installer);
    const result = await verifyWindowsUpdate(installer, flags.version, notes, publicKey);
    console.log(JSON.stringify({
      installer,
      version: flags.version,
      sha256: result.sha256,
      signature: result.signature,
      publicKey,
    }, null, 2));
    return;
  }

  throw new Error(
    'Expected keygen <private-key-file>, pubkey [private-key-file], sign --installer <path> --version <ver> --notes-file <path>, or verify --installer <path> --version <ver> --notes-file <path> [--public-key <hex>]',
  );
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  await runCli(process.argv.slice(2));
}
