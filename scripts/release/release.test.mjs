import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, generateKeyPairSync } from 'node:crypto';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  publishRelease,
  rebuildManifest,
  updateFixedManifest,
} from './publish.mjs';
import { loadReleaseConfig } from './release.mjs';
import {
  derivePublicKeyHex,
  keygen,
  signWindowsUpdate,
  verifyWindowsUpdate,
} from './windows-signing.mjs';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const signingScriptPath = resolve(scriptDir, 'windows-signing.mjs');
const SAMPLE_COMMIT = 'a'.repeat(40);
const SAMPLE_COMMIT_2 = 'b'.repeat(40);

function makeEd25519Pair() {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519');
  const pem = privateKey.export({ type: 'pkcs8', format: 'pem' });
  const hex = Buffer.from(publicKey.export({ format: 'jwk' }).x, 'base64url').toString('hex');
  return { pem, hex };
}

function createFakeGitHubClient({ initialTags = [], initialReleases = [] } = {}) {
  let nextReleaseId = 100;
  let nextAssetId = 1000;
  const tags = new Set(initialTags);
  const releases = new Map();
  const assetsById = new Map();
  const calls = [];

  for (const rel of initialReleases) {
    const id = rel.id ?? ++nextReleaseId;
    const assets = (rel.assets ?? []).map(asset => {
      const assetId = asset.id ?? ++nextAssetId;
      const data = Buffer.isBuffer(asset.data) ? asset.data : Buffer.from(asset.data ?? '');
      const record = {
        id: assetId,
        releaseId: id,
        name: asset.name,
        size: asset.size ?? data.length,
        state: asset.state ?? 'uploaded',
        url: `https://api.github.com/repos/Arturia552/avaloon/releases/assets/${assetId}`,
        data,
      };
      assetsById.set(assetId, record);
      return record;
    });
    const record = {
      id,
      tag_name: rel.tag_name,
      target_commitish: rel.target_commitish ?? SAMPLE_COMMIT,
      name: rel.name ?? rel.tag_name,
      body: rel.body ?? '',
      draft: Boolean(rel.draft),
      prerelease: Boolean(rel.prerelease),
      make_latest: rel.make_latest ?? 'false',
      upload_url: `https://uploads.github.com/repos/Arturia552/avaloon/releases/${id}/assets{?name,label}`,
      assets,
    };
    releases.set(id, record);
    if (!record.draft && record.tag_name) tags.add(record.tag_name);
  }

  function snapshotRelease(rel) {
    return {
      id: rel.id,
      tag_name: rel.tag_name,
      target_commitish: rel.target_commitish,
      name: rel.name,
      body: rel.body,
      draft: rel.draft,
      prerelease: rel.prerelease,
      make_latest: rel.make_latest,
      upload_url: rel.upload_url,
      assets: rel.assets.map(a => ({
        id: a.id,
        name: a.name,
        size: a.size,
        state: a.state,
        url: a.url,
      })),
    };
  }

  const client = {
    calls,
    tags,
    releases,
    assetsById,
    async listReleases() {
      calls.push({ op: 'listReleases' });
      return [...releases.values()].map(snapshotRelease);
    },
    async listTags() {
      calls.push({ op: 'listTags' });
      return [...tags];
    },
    async getReleaseByTag(tag) {
      calls.push({ op: 'getReleaseByTag', tag });
      const found = [...releases.values()].find(r => r.tag_name === tag && !r.draft);
      return found ? snapshotRelease(found) : null;
    },
    async getRelease(releaseId) {
      calls.push({ op: 'getRelease', releaseId });
      const found = releases.get(releaseId);
      if (!found) throw new Error(`Release not found: ${releaseId}`);
      return snapshotRelease(found);
    },
    async createRelease({ tag, targetCommitish, name, body, draft = true, prerelease = false, makeLatest = false }) {
      calls.push({ op: 'createRelease', tag, targetCommitish, draft, prerelease, makeLatest });
      if (!draft && [...releases.values()].some(r => !r.draft && r.tag_name === tag)) {
        throw new Error(`Published release already exists for ${tag}`);
      }
      const id = ++nextReleaseId;
      const record = {
        id,
        tag_name: tag,
        target_commitish: targetCommitish,
        name: name ?? tag,
        body: body ?? '',
        draft: Boolean(draft),
        prerelease: Boolean(prerelease),
        make_latest: makeLatest ? 'true' : 'false',
        upload_url: `https://uploads.github.com/repos/Arturia552/avaloon/releases/${id}/assets{?name,label}`,
        assets: [],
      };
      releases.set(id, record);
      if (!record.draft) tags.add(tag);
      return snapshotRelease(record);
    },
    async updateRelease(releaseId, patch) {
      calls.push({ op: 'updateRelease', releaseId, patch });
      const record = releases.get(releaseId);
      if (!record) throw new Error(`Release not found: ${releaseId}`);
      if (patch.draft === false && record.draft) {
        if ([...releases.values()].some(r => r.id !== releaseId && !r.draft && r.tag_name === record.tag_name)) {
          throw new Error(`Duplicate published tag ${record.tag_name}`);
        }
        record.draft = false;
        tags.add(record.tag_name);
      }
      if (patch.make_latest !== undefined) record.make_latest = patch.make_latest;
      if (patch.body !== undefined) record.body = patch.body;
      if (patch.name !== undefined) record.name = patch.name;
      return snapshotRelease(record);
    },
    async deleteRelease(releaseId) {
      calls.push({ op: 'deleteRelease', releaseId });
      const record = releases.get(releaseId);
      if (!record) throw new Error(`Release not found: ${releaseId}`);
      for (const asset of record.assets) assetsById.delete(asset.id);
      releases.delete(releaseId);
      return null;
    },
    async uploadAsset(release, { name, contentType, data }) {
      calls.push({ op: 'uploadAsset', releaseId: release.id, tag: release.tag_name, name, contentType });
      const record = releases.get(release.id);
      if (!record) throw new Error(`Release not found: ${release.id}`);
      if (record.assets.some(a => a.name === name)) {
        throw new Error(`Asset already exists on ${record.tag_name}: ${name}`);
      }
      const buffer = Buffer.isBuffer(data) ? Buffer.from(data) : Buffer.from(data);
      const id = ++nextAssetId;
      const asset = {
        id,
        releaseId: record.id,
        name,
        size: buffer.length,
        state: 'uploaded',
        url: `https://api.github.com/repos/Arturia552/avaloon/releases/assets/${id}`,
        data: buffer,
      };
      record.assets.push(asset);
      assetsById.set(id, asset);
      return { id, name, size: asset.size, state: asset.state, url: asset.url };
    },
    async deleteAsset(assetId) {
      calls.push({ op: 'deleteAsset', assetId });
      const asset = assetsById.get(assetId);
      if (!asset) throw new Error(`Asset not found: ${assetId}`);
      const rel = releases.get(asset.releaseId);
      if (rel) rel.assets = rel.assets.filter(a => a.id !== assetId);
      assetsById.delete(assetId);
      return null;
    },
    async downloadAsset(asset) {
      calls.push({ op: 'downloadAsset', assetId: asset.id, name: asset.name });
      const found = assetsById.get(asset.id);
      if (!found) throw new Error(`Asset not found: ${asset.id}`);
      return Buffer.from(found.data);
    },
    readAssetText(tag, assetName) {
      const rel = [...releases.values()].find(r => r.tag_name === tag && !r.draft);
      const asset = rel?.assets.find(a => a.name === assetName);
      return asset ? asset.data.toString('utf8') : null;
    },
  };

  return client;
}

async function createArtifactDir(t, platform, {
  installerContent = 'binary-installer-payload',
  sigstoreContent = '{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}',
} = {}) {
  const dir = await mkdtemp(join(tmpdir(), `avaloon-dist-${platform}-`));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const cfg = loadReleaseConfig().platforms[platform];
  await writeFile(join(dir, cfg.installer), installerContent);
  if (sigstoreContent !== null) {
    await writeFile(join(dir, cfg.sigstoreBundle), sigstoreContent, 'utf8');
  }
  return dir;
}

test('windows-signing.mjs matches Rust windows-update/v1 digest and drives signing from notes files only', async t => {
  const dir = await mkdtemp(join(tmpdir(), 'avaloon-win-sign-'));
  t.after(() => rm(dir, { recursive: true, force: true }));

  // Cross-language fixture copied from ext/native/src/windows_update/signature.rs
  const rustFixturePath = join(dir, 'rust-fixture.exe');
  await writeFile(rustFixturePath, 'Avaloon installer fixture');
  await writeFile(
    `${rustFixturePath}.sig`,
    '30890549d83e333bddddaddad1007e8e1a529df1bfa265c53302f8b6d8798764'
      + '76427a58ed7cd01bbfb7e2cc4724cd29ef2f323d5ea61fe22b7f9771d72ea505',
  );
  const verifiedRust = await verifyWindowsUpdate(
    rustFixturePath,
    '1.2.3',
    '更新说明\n第二行',
    'ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c',
  );
  assert.equal(verifiedRust.sha256, 'fb420a9dcb795b05333f9ce6c35b93c6faf07036aacb12ad1bc4b27f8556b5a4');

  // Programmatic keygen + sign + verify + tamper rejection
  const keyFile = join(dir, 'update.pem');
  const pubHex = await keygen(keyFile);
  assert.match(pubHex, /^[0-9a-f]{64}$/);
  const pem = await readFile(keyFile, 'utf8');
  assert.equal(derivePublicKeyHex(pem), pubHex);

  const installerPath = join(dir, 'Avaloon-setup.exe');
  await writeFile(installerPath, 'setup-binary');
  const notesFile = join(dir, '0.2.41.md');
  await writeFile(notesFile, '更新日志第一行\r\n第二行\r\n', 'utf8');

  // CLI sign & verify round-trip
  const signOut = JSON.parse(execFileSync(
    process.execPath,
    [signingScriptPath, 'sign', '--installer', installerPath, '--version', '0.2.41', '--notes-file', notesFile],
    { encoding: 'utf8', env: { ...process.env, WINDOWS_UPDATE_PRIVATE_KEY: pem, WINDOWS_UPDATE_PUBLIC_KEY: pubHex } },
  ));
  assert.equal(signOut.publicKey, pubHex);
  assert.equal(signOut.sha256, createHash('sha256').update('setup-binary').digest('hex'));

  const verifyOut = JSON.parse(execFileSync(
    process.execPath,
    [signingScriptPath, 'verify', '--installer', installerPath, '--version', '0.2.41', '--notes-file', notesFile, '--public-key', pubHex],
    { encoding: 'utf8' },
  ));
  assert.equal(verifyOut.signature, signOut.signature);

  // CLI pubkey
  const pubOut = execFileSync(process.execPath, [signingScriptPath, 'pubkey', keyFile], { encoding: 'utf8' }).trim();
  assert.equal(pubOut, pubHex);

  // Tampering fails verification
  await assert.rejects(verifyWindowsUpdate(installerPath, '0.2.42', '更新日志第一行\n第二行', pubHex), /Invalid Windows update signature/);
  await assert.rejects(verifyWindowsUpdate(installerPath, '0.2.41', '篡改后的说明', pubHex), /Invalid Windows update signature/);
  await assert.rejects(signWindowsUpdate(installerPath, '0.2.41', '   ', pem), /Missing Windows release notes/);

  // Missing notes file fails CLI without any git fallback
  assert.throws(
    () => execFileSync(
      process.execPath,
      [signingScriptPath, 'sign', '--installer', installerPath, '--version', '0.2.41', '--notes-file', join(dir, 'missing.md')],
      { encoding: 'utf8', stdio: 'pipe', env: { ...process.env, WINDOWS_UPDATE_PRIVATE_KEY: pem, WINDOWS_UPDATE_PUBLIC_KEY: '' } },
    ),
    /Missing release notes file/,
  );
});

test('publishRelease executes full ordered flow for Windows and Android with make_latest=false and %2B encoding', async t => {
  const client = createFakeGitHubClient();
  const { pem, hex } = makeEd25519Pair();

  // Windows publish
  const winDir = await createArtifactDir(t, 'windows', { installerContent: 'win-setup-0.2.41' });
  const winNotes = join(winDir, '0.2.41.md');
  await writeFile(winNotes, 'Windows 0.2.41 正式发布\r\n', 'utf8');
  await signWindowsUpdate(join(winDir, 'Avaloon-setup.exe'), '0.2.41', 'Windows 0.2.41 正式发布', pem);

  const winOutcome = await publishRelease({
    client,
    platform: 'windows',
    version: '0.2.41',
    tag: 'windows-v0.2.41',
    commit: SAMPLE_COMMIT,
    notesFile: winNotes,
    dir: winDir,
    env: { WINDOWS_UPDATE_PUBLIC_KEY: hex },
  });
  assert.equal(winOutcome.published, true);
  assert.equal(winOutcome.tag, 'windows-v0.2.41');
  assert.equal(winOutcome.manifestUrl, 'https://github.com/Arturia552/avaloon/releases/download/windows-latest/update.json');

  const winFormal = [...client.releases.values()].find(r => r.tag_name === 'windows-v0.2.41');
  assert.equal(winFormal.draft, false);
  assert.equal(winFormal.make_latest, 'false');
  assert.equal(winFormal.target_commitish, SAMPLE_COMMIT);
  assert.equal(winFormal.body, 'Windows 0.2.41 正式发布');
  assert.deepEqual(
    winFormal.assets.map(a => a.name).sort(),
    ['Avaloon-setup.exe', 'Avaloon-setup.exe.sigstore.json', 'update.json'],
  );

  const winLatestManifest = JSON.parse(client.readAssetText('windows-latest', 'update.json'));
  assert.deepEqual(winLatestManifest, winOutcome.manifest);
  assert.equal(winLatestManifest.url, 'https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avaloon-setup.exe');
  assert.equal(winLatestManifest.sha256, createHash('sha256').update('win-setup-0.2.41').digest('hex'));
  assert.match(winLatestManifest.signature, /^[0-9a-f]{128}$/);

  // Android publish
  const andDir = await createArtifactDir(t, 'android', { installerContent: 'android-apk-0.2.59' });
  const andNotes = join(andDir, '0.2.59.md');
  await writeFile(andNotes, 'Android 0.2.59 正式发布\n', 'utf8');

  const andOutcome = await publishRelease({
    client,
    platform: 'android',
    version: '0.2.59',
    build: 61,
    tag: 'android-v0.2.59+61',
    commit: SAMPLE_COMMIT_2,
    notesFile: andNotes,
    dir: andDir,
    verify: async () => ({ versionCode: '61', versionName: '0.2.59' }),
  });
  assert.equal(andOutcome.published, true);
  assert.equal(andOutcome.build, 61);
  assert.equal(andOutcome.manifest.url, 'https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avaloon.apk');

  const andLatestManifest = JSON.parse(client.readAssetText('android-latest', 'update.json'));
  assert.deepEqual(andLatestManifest, andOutcome.manifest);

  // Duplicate publish of same version is rejected without overwriting existing formal release
  await assert.rejects(
    publishRelease({
      client,
      platform: 'windows',
      version: '0.2.41',
      tag: 'windows-v0.2.41',
      commit: SAMPLE_COMMIT,
      notesFile: winNotes,
      dir: winDir,
      env: { WINDOWS_UPDATE_PUBLIC_KEY: hex },
    }),
    /already exists/,
  );

  // Stale Android build is rejected before touching GitHub releases
  const releaseCountBefore = client.releases.size;
  await assert.rejects(
    publishRelease({
      client,
      platform: 'android',
      version: '0.2.60',
      build: 61,
      tag: 'android-v0.2.60+61',
      commit: SAMPLE_COMMIT_2,
      notesFile: andNotes,
      dir: andDir,
      verify: async () => ({ versionCode: '61', versionName: '0.2.60' }),
    }),
    /Stale Android build 61: expected 62/,
  );
  assert.equal(client.releases.size, releaseCountBefore);
});

test('fixed manifest failure restores previous manifest while keeping formal release, and rebuild-manifest recovers', async t => {
  const client = createFakeGitHubClient();
  const dir1 = await createArtifactDir(t, 'android', { installerContent: 'apk-v1' });
  const dir2 = await createArtifactDir(t, 'android', { installerContent: 'apk-v2' });

  // Publish v1 cleanly
  const v1 = await publishRelease({
    client,
    platform: 'android',
    version: '0.2.59',
    build: 61,
    tag: 'android-v0.2.59+61',
    commit: SAMPLE_COMMIT,
    notes: 'Android 0.2.59',
    dir: dir1,
    verify: async () => ({ versionCode: '61', versionName: '0.2.59' }),
  });
  assert.equal(JSON.parse(client.readAssetText('android-latest', 'update.json')).version, '0.2.59');

  // Publish v2 where uploading update.json to android-latest fails once
  const originalUpload = client.uploadAsset.bind(client);
  let failLatestUpload = true;
  client.uploadAsset = async (release, asset) => {
    if (failLatestUpload && release.tag_name === 'android-latest' && asset.name === 'update.json') {
      failLatestUpload = false;
      throw new Error('github 502 on android-latest');
    }
    return originalUpload(release, asset);
  };

  await assert.rejects(
    publishRelease({
      client,
      platform: 'android',
      version: '0.2.60',
      build: 62,
      tag: 'android-v0.2.60+62',
      commit: SAMPLE_COMMIT_2,
      notes: 'Android 0.2.60',
      dir: dir2,
      verify: async () => ({ versionCode: '62', versionName: '0.2.60' }),
    }),
    /previous manifest restored and formal release android-v0\.2\.60\+62 preserved/,
  );

  // Formal release v2 was preserved AND android-latest was rolled back to v1!
  assert.ok(client.tags.has('android-v0.2.60+62'));
  assert.deepEqual(JSON.parse(client.readAssetText('android-latest', 'update.json')), v1.manifest);

  // rebuild-manifest recovers android-latest directly from the highest archived formal release (v2)
  const rebuilt = await rebuildManifest({ client, platform: 'android' });
  assert.equal(rebuilt.rebuilt, true);
  assert.equal(rebuilt.sourceTag, 'android-v0.2.60+62');
  assert.equal(JSON.parse(client.readAssetText('android-latest', 'update.json')).version, '0.2.60');
  assert.equal(JSON.parse(client.readAssetText('android-latest', 'update.json')).build, 62);

  // Anti-downgrade: late job trying to write older v1 manifest onto android-latest is rejected
  await assert.rejects(
    updateFixedManifest({ client, platform: 'android', manifest: v1.manifest }),
    /Refusing to downgrade android-latest manifest from 0\.2\.60 to 0\.2\.59/,
  );
  assert.equal(JSON.parse(client.readAssetText('android-latest', 'update.json')).version, '0.2.60');

  // rebuild-manifest refuses downgrade via older explicit --tag and refuses *-latest tags
  await assert.rejects(
    rebuildManifest({ client, platform: 'android', tag: 'android-v0.2.59+61' }),
    /Refusing to downgrade android-latest/,
  );
  await assert.rejects(
    rebuildManifest({ client, platform: 'android', tag: 'android-latest' }),
    /Invalid formal release tag/,
  );

  // rebuild-manifest can repair a corrupted update.json on android-latest
  const latestRel = [...client.releases.values()].find(r => r.tag_name === 'android-latest');
  latestRel.assets[0].data = Buffer.from('{corrupted-json');
  const repaired = await rebuildManifest({ client, platform: 'android' });
  assert.equal(repaired.sourceTag, 'android-v0.2.60+62');
  assert.equal(JSON.parse(client.readAssetText('android-latest', 'update.json')).version, '0.2.60');

  // Verification failure after upload deletes the bad uploaded asset and restores previous manifest
  const dir3 = await createArtifactDir(t, 'android', { installerContent: 'apk-v3' });
  const originalDownload = client.downloadAsset.bind(client);
  let corruptVerifyOnce = true;
  client.downloadAsset = async asset => {
    const data = await originalDownload(asset);
    if (corruptVerifyOnce && asset.name === 'update.json' && data.toString('utf8').includes('"0.2.61"')) {
      const rel = client.releases.get(client.assetsById.get(asset.id)?.releaseId);
      if (rel?.tag_name === 'android-latest') {
        corruptVerifyOnce = false;
        return Buffer.from(data.toString('utf8').replace('0.2.61', '0.2.99'));
      }
    }
    return data;
  };
  await assert.rejects(
    publishRelease({
      client,
      platform: 'android',
      version: '0.2.61',
      build: 63,
      tag: 'android-v0.2.61+63',
      commit: SAMPLE_COMMIT,
      notes: 'Android 0.2.61',
      dir: dir3,
      verify: async () => ({ versionCode: '63', versionName: '0.2.61' }),
    }),
    /previous manifest restored and formal release android-v0\.2\.61\+63 preserved/,
  );
  assert.equal(JSON.parse(client.readAssetText('android-latest', 'update.json')).version, '0.2.60');
  assert.ok(client.tags.has('android-v0.2.61+63'));
});
