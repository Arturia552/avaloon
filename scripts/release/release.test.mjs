import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, generateKeyPairSync } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  createGitHubClient,
  parseApkBadging,
  publishRelease,
  rebuildManifest,
  updateFixedManifest,
  verifyInstaller,
} from './publish.mjs';
import {
  ZERO_SHA,
  analyzeFormalHistory,
  buildManifest,
  compareVersions,
  detectReleases,
  formatReleaseTag,
  loadReleaseConfig,
  manifestUrl,
  parseFormalReleaseTag,
  parseVersion,
  patchAndroidBuild,
  recheckRelease,
  releaseAssetUrl,
  validateManifest,
  validateReleaseRecheck,
} from './release.mjs';
import {
  derivePublicKeyHex,
  keygen,
  signWindowsUpdate,
  verifyWindowsUpdate,
} from './windows-signing.mjs';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const releaseScriptPath = resolve(scriptDir, 'release.mjs');
const signingScriptPath = resolve(scriptDir, 'windows-signing.mjs');
const SAMPLE_COMMIT = 'a'.repeat(40);
const SAMPLE_COMMIT_2 = 'b'.repeat(40);

function makeEd25519Pair() {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519');
  const pem = privateKey.export({ type: 'pkcs8', format: 'pem' });
  const hex = Buffer.from(publicKey.export({ format: 'jwk' }).x, 'base64url').toString('hex');
  return { pem, hex };
}

async function createTempRepo(t, { withBareRemote = false } = {}) {
  const cwd = await mkdtemp(join(tmpdir(), 'avalonz-release-repo-'));
  t.after(() => rm(cwd, { recursive: true, force: true }));
  const git = (...args) => execFileSync('git', args, { cwd, encoding: 'utf8' }).trim();
  const write = async (relPath, content) => {
    const full = join(cwd, relPath);
    await mkdir(dirname(full), { recursive: true });
    await writeFile(full, content, 'utf8');
  };

  git('init', '-q');
  git('config', 'user.name', 'Release Test');
  git('config', 'user.email', 'release@example.com');
  git('config', 'commit.gpgSign', 'false');
  git('config', 'core.hooksPath', '.git/no-hooks');

  await write('nsh.json', `${JSON.stringify({ name: 'Avalonz', version: '0.2.40', build: 21 }, null, 2)}\n`);
  await write('mobile/nsh.json', `${JSON.stringify({ name: 'Avalonz', version: '0.2.58', build: 60 }, null, 2)}\n`);
  await write('README.md', 'initial\n');
  git('add', '.');
  git('commit', '-qm', 'initial commit');

  let remoteDir = null;
  if (withBareRemote) {
    remoteDir = await mkdtemp(join(tmpdir(), 'avalonz-release-remote-'));
    t.after(() => rm(remoteDir, { recursive: true, force: true }));
    execFileSync('git', ['init', '--bare', '-q'], { cwd: remoteDir });
    git('remote', 'add', 'origin', remoteDir);
    git('push', '-q', 'origin', 'HEAD:refs/heads/main');
  }

  return {
    cwd,
    remoteDir,
    git,
    write,
    commit(message) {
      git('add', '-A');
      git('commit', '-qm', message);
      return git('rev-parse', 'HEAD');
    },
  };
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
  const dir = await mkdtemp(join(tmpdir(), `avalonz-dist-${platform}-`));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const cfg = loadReleaseConfig().platforms[platform];
  await writeFile(join(dir, cfg.installer), installerContent);
  if (sigstoreContent !== null) {
    await writeFile(join(dir, cfg.sigstoreBundle), sigstoreContent, 'utf8');
  }
  return dir;
}

test('config.json contains only GitHub Releases settings and produces canonical %2B URLs', () => {
  const config = loadReleaseConfig();
  assert.equal(config.repository, 'Arturia552/avaloon');
  assert.equal(config.androidBaselineBuild, 60);
  assert.equal(config.origin, undefined);
  assert.equal(config.bucket, undefined);
  assert.equal(config.prefix, undefined);

  assert.equal(
    manifestUrl('windows', config),
    'https://github.com/Arturia552/avaloon/releases/download/windows-latest/update.json',
  );
  assert.equal(
    manifestUrl('android', config),
    'https://github.com/Arturia552/avaloon/releases/download/android-latest/update.json',
  );
  assert.equal(formatReleaseTag('windows', '0.2.41', undefined, config), 'windows-v0.2.41');
  assert.equal(formatReleaseTag('android', '0.2.59', 61, config), 'android-v0.2.59+61');
  assert.throws(() => formatReleaseTag('windows', '0.2.41', 1, config), /do not accept a build number/);
  assert.equal(
    releaseAssetUrl('windows-v0.2.41', 'Avalonz-setup.exe', config),
    'https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe',
  );
  assert.equal(
    releaseAssetUrl('android-v0.2.59+61', 'Avalonz.apk', config),
    'https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk',
  );

  const androidManifest = buildManifest({
    platform: 'android',
    version: '0.2.59',
    build: 61,
    tag: 'android-v0.2.59+61',
    commit: SAMPLE_COMMIT,
    notes: '修复已知问题\r\n优化体验\r\n',
    config,
  });
  assert.equal(androidManifest.url, 'https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk');
  assert.equal(androidManifest.notes, '修复已知问题\n优化体验');
  assert.equal(androidManifest.build, 61);
  validateManifest(androidManifest, 'android', config);

  assert.throws(
    () => validateManifest({ ...androidManifest, url: androidManifest.url.replace('%2B', '+') }, 'android', config),
    /Manifest URL/,
  );
  assert.throws(
    () => validateManifest({ ...androidManifest, build: 62 }, 'android', config),
    /does not match tag/,
  );
});

test('strict version validation and formal history scanning exclude latest, abnormal, draft, and prerelease tags', () => {
  assert.deepEqual(parseVersion('0.2.41'), [0n, 2n, 41n]);
  assert.equal(compareVersions('0.2.9', '0.2.10'), -1);
  for (const invalid of ['v0.2.41', '01.2.3', '0.2', '0.2.41-rc.1', '0.2.41+61', '', null]) {
    assert.throws(() => parseVersion(invalid), /Invalid release version/);
  }

  assert.deepEqual(parseFormalReleaseTag('windows-v0.2.41'), {
    platform: 'windows',
    version: '0.2.41',
    tag: 'windows-v0.2.41',
  });
  assert.deepEqual(parseFormalReleaseTag('android-v0.2.59+61'), {
    platform: 'android',
    version: '0.2.59',
    build: 61,
    tag: 'android-v0.2.59+61',
  });

  for (const ignored of [
    'windows-latest',
    'android-latest',
    'custom-latest',
    'windows-v0.2.41-beta.1',
    'windows-v0.2.41+1',
    'android-v0.2.59',
    'android-v0.2.59+0',
    'android-v0.2.59+061',
    'android-v0.2.59+abc',
    'android-v0.2.59-rc.1+61',
    'v0.2.40',
  ]) {
    assert.equal(parseFormalReleaseTag(ignored), null, `expected ${ignored} to be ignored`);
  }

  // Baseline when no formal Android tags exist yet
  const emptyHistory = analyzeFormalHistory({ tags: ['windows-latest', 'android-latest', 'v0.2.40'] });
  assert.equal(emptyHistory.android.maxBuild, 0);
  assert.equal(emptyHistory.android.nextBuild, 61);

  const history = analyzeFormalHistory({
    tags: [
      'windows-latest',
      'android-latest',
      'windows-v0.2.40',
      'windows-v0.2.41-rc.1',
      'android-v0.2.57+59',
      'android-v0.2.59+61',
      'android-v0.2.60-rc.1+99',
      'android-v0.2.60',
      'android-v0.2.61+88',
    ],
    releases: [
      { tag_name: 'android-v0.2.61+88', draft: false, prerelease: true },
      { tag_name: 'android-v0.2.62+95', draft: true, prerelease: false },
      { tag_name: 'windows-v0.2.40', draft: false, prerelease: false },
    ],
  });
  assert.equal(history.windows.latest.version, '0.2.40');
  assert.equal(history.android.latest.version, '0.2.59');
  assert.equal(history.android.maxBuild, 61);
  assert.equal(history.android.nextBuild, 62);
});

test('detectReleases compares only version fields, supports independent pause and no-bump notes recovery', async t => {
  const repo = await createTempRepo(t);
  const c0 = repo.git('rev-parse', 'HEAD');

  // 1. Ordinary code commit + non-version config field edits do not trigger releases.
  await repo.write('README.md', 'code change\n');
  await repo.write('nsh.json', `${JSON.stringify({ name: 'Avalonz', version: '0.2.40', build: 99, icon: 'new.png' }, null, 2)}\n`);
  await repo.write('mobile/nsh.json', `${JSON.stringify({ name: 'Avalonz', version: '0.2.58', build: 999 }, null, 2)}\n`);
  const c1 = repo.commit('ordinary changes');

  const unchanged = await detectReleases({ before: c0, after: c1, cwd: repo.cwd, tags: [], releases: [] });
  assert.equal(unchanged.windows.shouldRelease, false);
  assert.equal(unchanged.windows.reason, 'unchanged');
  assert.equal(unchanged.android.shouldRelease, false);
  assert.equal(unchanged.android.reason, 'unchanged');

  // 2. Dual bump where Android has notes and Windows is missing notes: Windows pauses without blocking Android.
  await repo.write('nsh.json', `${JSON.stringify({ name: 'Avalonz', version: '0.2.41', build: 21 }, null, 2)}\n`);
  await repo.write('mobile/nsh.json', `${JSON.stringify({ name: 'Avalonz', version: '0.2.59', build: 60 }, null, 2)}\n`);
  await repo.write('release-notes/android/0.2.59.md', 'Android 0.2.59 更新说明\n');
  const c2 = repo.commit('bump both platforms, forget windows notes');

  const partial = await detectReleases({ before: c1, after: c2, cwd: repo.cwd, tags: [], releases: [] });
  assert.equal(partial.windows.shouldRelease, false);
  assert.equal(partial.windows.status, 'paused');
  assert.equal(partial.windows.reason, 'missing-notes');
  assert.match(partial.windows.pauseReason, /release-notes\/windows\/0\.2\.41\.md/);
  assert.equal(partial.windows.tag, 'windows-v0.2.41');

  assert.equal(partial.android.shouldRelease, true);
  assert.equal(partial.android.status, 'ready');
  assert.equal(partial.android.trigger, 'version-bump');
  assert.equal(partial.android.version, '0.2.59');
  assert.equal(partial.android.build, 61);
  assert.equal(partial.android.tag, 'android-v0.2.59+61');
  assert.equal(partial.android.notesPath, 'release-notes/android/0.2.59.md');
  assert.equal(partial.android.commit, c2);

  // 3. Adding empty Windows release notes keeps Windows paused (never falls back to commit message).
  await repo.write('release-notes/windows/0.2.41.md', '   \n\t\n');
  const c3 = repo.commit('this commit message must never become release notes');

  const stillPaused = await detectReleases({
    before: c2,
    after: c3,
    cwd: repo.cwd,
    tags: ['android-v0.2.59+61'],
    releases: [],
  });
  assert.equal(stillPaused.windows.shouldRelease, false);
  assert.equal(stillPaused.windows.status, 'paused');
  assert.equal(stillPaused.windows.reason, 'empty-notes');
  assert.equal(stillPaused.android.shouldRelease, false);
  assert.equal(stillPaused.android.reason, 'unchanged');

  // 4. Filling in Windows release notes recovers release WITHOUT bumping version again.
  await repo.write('release-notes/windows/0.2.41.md', '- 修复 Windows 更新问题\n');
  const c4 = repo.commit('fill windows 0.2.41 release notes');

  const recovered = await detectReleases({
    before: c3,
    after: c4,
    cwd: repo.cwd,
    tags: ['android-v0.2.59+61'],
    releases: [],
  });
  assert.equal(recovered.windows.shouldRelease, true);
  assert.equal(recovered.windows.status, 'ready');
  assert.equal(recovered.windows.trigger, 'notes-recovery');
  assert.equal(recovered.windows.version, '0.2.41');
  assert.equal(recovered.windows.tag, 'windows-v0.2.41');
  assert.equal(recovered.android.shouldRelease, false);

  // 5. Editing notes after formal tag is already released does not re-trigger.
  await repo.write('release-notes/windows/0.2.41.md', '- 修复 Windows 更新问题（补充）\n');
  const c5 = repo.commit('typo fix in already-released notes');

  const afterPublish = await detectReleases({
    before: c4,
    after: c5,
    cwd: repo.cwd,
    tags: ['windows-v0.2.41', 'android-v0.2.59+61'],
    releases: [],
  });
  assert.equal(afterPublish.windows.shouldRelease, false);
  assert.equal(afterPublish.windows.reason, 'already-released');

  // 6. workflow_dispatch (empty before) with platform=auto skips released platform and picks unreleased.
  const dispatchAuto = await detectReleases({
    before: '',
    after: c4,
    platform: 'auto',
    cwd: repo.cwd,
    tags: ['android-v0.2.59+61'],
    releases: [],
  });
  assert.equal(dispatchAuto.windows.shouldRelease, true);
  assert.equal(dispatchAuto.windows.trigger, 'manual');
  assert.equal(dispatchAuto.android.shouldRelease, false);
  assert.equal(dispatchAuto.android.reason, 'already-released');

  // 7. workflow_dispatch explicit platform rejects duplicate version; initial zero-sha push skips.
  await assert.rejects(
    detectReleases({
      before: '',
      after: c4,
      platform: 'android',
      cwd: repo.cwd,
      tags: ['android-v0.2.59+61'],
      releases: [],
    }),
    /Duplicate release version for android: 0\.2\.59/,
  );

  const initialPush = await detectReleases({
    before: ZERO_SHA,
    after: c4,
    platform: 'auto',
    cwd: repo.cwd,
    tags: [],
    releases: [],
  });
  assert.equal(initialPush.windows.shouldRelease, false);
  assert.equal(initialPush.windows.reason, 'initial-push');
  assert.equal(initialPush.android.shouldRelease, false);
  assert.equal(initialPush.android.reason, 'initial-push');
});

test('detectReleases rejects illegal versions, downgrades, and duplicates', async t => {
  const repo = await createTempRepo(t);
  const c0 = repo.git('rev-parse', 'HEAD');

  // Downgrade vs previous commit (even before any tags exist)
  await repo.write('nsh.json', `${JSON.stringify({ version: '0.2.39' }, null, 2)}\n`);
  const cDown = repo.commit('downgrade windows');
  await assert.rejects(
    detectReleases({ before: c0, after: cDown, cwd: repo.cwd, tags: [], releases: [] }),
    /Refusing downgrade for windows: 0\.2\.40 -> 0\.2\.39/,
  );

  // Illegal prerelease version
  await repo.write('nsh.json', `${JSON.stringify({ version: '0.2.41-beta.1' }, null, 2)}\n`);
  const cBad = repo.commit('illegal prerelease');
  await assert.rejects(
    detectReleases({ before: c0, after: cBad, cwd: repo.cwd, tags: [], releases: [] }),
    /Invalid release version: 0\.2\.41-beta\.1/,
  );

  // Duplicate against existing formal tag
  await repo.write('nsh.json', `${JSON.stringify({ version: '0.2.41' }, null, 2)}\n`);
  await repo.write('release-notes/windows/0.2.41.md', 'notes\n');
  const cDup = repo.commit('bump to existing tag');
  await assert.rejects(
    detectReleases({ before: c0, after: cDup, cwd: repo.cwd, tags: ['windows-v0.2.41'], releases: [] }),
    /Duplicate release version for windows: 0\.2\.41/,
  );

  // Downgrade against existing higher formal tag
  await assert.rejects(
    detectReleases({ before: c0, after: cDup, cwd: repo.cwd, tags: ['windows-v0.2.42'], releases: [] }),
    /Refusing downgrade for windows: 0\.2\.41 < 0\.2\.42/,
  );
});

test('patchAndroidBuild modifies only working copy mobile/nsh.json without any git write', async t => {
  const repo = await createTempRepo(t);
  const beforeCount = repo.git('rev-list', '--count', 'HEAD');

  const patched = await patchAndroidBuild(62, { cwd: repo.cwd });
  assert.equal(patched.previousBuild, 60);
  assert.equal(patched.build, 62);
  assert.equal(patched.version, '0.2.58');

  const workingCopy = JSON.parse(await readFile(join(repo.cwd, 'mobile/nsh.json'), 'utf8'));
  assert.equal(workingCopy.build, 62);
  assert.equal(workingCopy.version, '0.2.58');

  // HEAD and git index remain completely untouched.
  assert.equal(repo.git('rev-list', '--count', 'HEAD'), beforeCount);
  assert.equal(repo.git('diff', '--cached', '--name-only'), '');
  assert.equal(JSON.parse(repo.git('show', 'HEAD:mobile/nsh.json')).build, 60);

  for (const invalid of [0, -5, '062', '62.1', '2147483648']) {
    await assert.rejects(patchAndroidBuild(invalid, { cwd: repo.cwd }), /Invalid Android build/);
  }
});

test('recheckRelease enforces freshness against remote git tags and blocks stale Android builds', async t => {
  const repo = await createTempRepo(t, { withBareRemote: true });

  // Initially passes for Android 0.2.59 with build 61
  const ok = await recheckRelease({
    platform: 'android',
    version: '0.2.59',
    build: 61,
    cwd: repo.cwd,
    token: '',
  });
  assert.equal(ok.ok, true);
  assert.equal(ok.tag, 'android-v0.2.59+61');
  assert.equal(ok.expectedBuild, 61);

  // Push a concurrent formal Android tag directly into the bare remote (not present locally!)
  const head = repo.git('rev-parse', 'HEAD');
  execFileSync('git', ['update-ref', 'refs/tags/android-v0.2.59+61', head], { cwd: repo.remoteDir });

  // Same version now fails as duplicate
  await assert.rejects(
    recheckRelease({ platform: 'android', version: '0.2.59', build: 61, cwd: repo.cwd, token: '' }),
    /already exists/,
  );

  // Newer version built with stale build 61 is rejected with rebuild guidance
  await assert.rejects(
    recheckRelease({ platform: 'android', version: '0.2.60', build: 61, cwd: repo.cwd, token: '' }),
    /Stale Android build 61: expected 62.*rebuild required/,
  );

  // Rebuilt with fresh build 62 passes
  const fresh = await recheckRelease({
    platform: 'android',
    version: '0.2.60',
    build: 62,
    cwd: repo.cwd,
    token: '',
  });
  assert.equal(fresh.ok, true);
  assert.equal(fresh.tag, 'android-v0.2.60+62');

  // Windows rejects passing --build and rejects downgrade
  assert.throws(
    () => validateReleaseRecheck({ platform: 'windows', version: '0.2.41', build: 1, tags: [] }),
    /does not accept --build/,
  );
  assert.throws(
    () => validateReleaseRecheck({ platform: 'windows', version: '0.2.40', tags: ['windows-v0.2.41'] }),
    /Refusing downgrade for windows: 0\.2\.40 < 0\.2\.41/,
  );
});

test('windows-signing.mjs matches Rust windows-update/v1 digest and drives signing from notes files only', async t => {
  const dir = await mkdtemp(join(tmpdir(), 'avalonz-win-sign-'));
  t.after(() => rm(dir, { recursive: true, force: true }));

  // Cross-language fixture copied from ext/workbench-native/src/windows_update/signature.rs
  const rustFixturePath = join(dir, 'rust-fixture.exe');
  await writeFile(rustFixturePath, 'Avalonz installer fixture');
  await writeFile(
    `${rustFixturePath}.sig`,
    '6b7774837f783980242f1fb0793a1f178920715accda444bf82c3f31d34a255c'
      + '370b7843a0f645c8128f39b410b92539f79b0c0d64aadcd5889a1cc0fb7fa107',
  );
  const verifiedRust = await verifyWindowsUpdate(
    rustFixturePath,
    '1.2.3',
    '更新说明\n第二行',
    'e83e843efd912a3195ad3255b35fe5d7e57989da084d6c0fa3485335f03a838e',
  );
  assert.equal(verifiedRust.sha256, '2469cf890a7ee11c2ebdf8bb0ccef795d78638d9cf08d5b4b3483111f0c8f34d');

  // Programmatic keygen + sign + verify + tamper rejection
  const keyFile = join(dir, 'update.pem');
  const pubHex = await keygen(keyFile);
  assert.match(pubHex, /^[0-9a-f]{64}$/);
  const pem = await readFile(keyFile, 'utf8');
  assert.equal(derivePublicKeyHex(pem), pubHex);

  const installerPath = join(dir, 'Avalonz-setup.exe');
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

test('Android verifyInstaller checks apksigner plus aapt2 versionCode and versionName', async t => {
  const sdkDir = await mkdtemp(join(tmpdir(), 'avalonz-android-sdk-'));
  t.after(() => rm(sdkDir, { recursive: true, force: true }));
  const btDir = join(sdkDir, 'build-tools', '35.0.0');
  await mkdir(btDir, { recursive: true });
  const ext = process.platform === 'win32' ? '.bat' : '';
  await writeFile(join(btDir, `apksigner${ext}`), 'stub');
  await writeFile(join(btDir, `aapt2${ext}`), 'stub');

  const env = { ANDROID_HOME: sdkDir };
  const release = { platform: 'android', version: '0.2.59', build: 61 };

  assert.deepEqual(
    parseApkBadging("package: name='dev.workbench.mobile' versionName='0.2.59' versionCode='61'"),
    { versionCode: '61', versionName: '0.2.59' },
  );

  const calls = [];
  const ok = await verifyInstaller('/tmp/Avalonz.apk', release, 'notes', env, (tool, args) => {
    calls.push({ tool, args });
    if (args[0] === 'dump') {
      return "package: name='dev.workbench.mobile' versionCode='61' versionName='0.2.59' compileSdkVersion='35'\n";
    }
    return 'Verifies\n';
  });
  assert.deepEqual(ok, { versionCode: '61', versionName: '0.2.59' });
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[0].args, ['verify', '--verbose', '/tmp/Avalonz.apk']);
  assert.deepEqual(calls[1].args, ['dump', 'badging', '/tmp/Avalonz.apk']);

  await assert.rejects(
    verifyInstaller('/tmp/Avalonz.apk', release, 'notes', env, (_tool, args) => (
      args[0] === 'dump' ? "package: name='dev.workbench.mobile' versionCode='60' versionName='0.2.59'\n" : ''
    )),
    /APK versionCode 60 differs from Android build 61/,
  );

  await assert.rejects(
    verifyInstaller('/tmp/Avalonz.apk', release, 'notes', env, (_tool, args) => (
      args[0] === 'dump' ? "package: name='dev.workbench.mobile' versionCode='61' versionName='0.2.58'\n" : ''
    )),
    /APK versionName 0\.2\.58 differs from Android version 0\.2\.59/,
  );

  await assert.rejects(
    verifyInstaller('/tmp/Avalonz.apk', release, 'notes', env, (_tool, args) => {
      if (args[0] === 'verify') throw new Error('DOES NOT VERIFY');
      return '';
    }),
    /DOES NOT VERIFY/,
  );
});

test('publishRelease executes full ordered flow for Windows and Android with make_latest=false and %2B encoding', async t => {
  const client = createFakeGitHubClient();
  const { pem, hex } = makeEd25519Pair();

  // Windows publish
  const winDir = await createArtifactDir(t, 'windows', { installerContent: 'win-setup-0.2.41' });
  const winNotes = join(winDir, '0.2.41.md');
  await writeFile(winNotes, 'Windows 0.2.41 正式发布\r\n', 'utf8');
  await signWindowsUpdate(join(winDir, 'Avalonz-setup.exe'), '0.2.41', 'Windows 0.2.41 正式发布', pem);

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
    ['Avalonz-setup.exe', 'Avalonz-setup.exe.sigstore.json', 'update.json'],
  );

  const winLatestManifest = JSON.parse(client.readAssetText('windows-latest', 'update.json'));
  assert.deepEqual(winLatestManifest, winOutcome.manifest);
  assert.equal(winLatestManifest.url, 'https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe');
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
  assert.equal(andOutcome.manifest.url, 'https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk');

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

test('publishRelease aborts before write on invalid artifacts and cleans up draft when formal upload fails', async t => {
  const client = createFakeGitHubClient();

  // Missing sigstore bundle rejects before any GitHub API call
  const missingSigDir = await createArtifactDir(t, 'android', { sigstoreContent: null });
  await assert.rejects(
    publishRelease({
      client,
      platform: 'android',
      version: '0.2.59',
      build: 61,
      tag: 'android-v0.2.59+61',
      commit: SAMPLE_COMMIT,
      notes: 'Android notes',
      dir: missingSigDir,
      verify: async () => ({ versionCode: '61', versionName: '0.2.59' }),
    }),
    /Missing release artifact \(Avalonz\.apk\.sigstore\.json\)/,
  );
  assert.equal(client.calls.length, 0);

  // Invalid sigstore JSON rejects before any GitHub API call
  const badSigDir = await createArtifactDir(t, 'android', { sigstoreContent: '{not-json' });
  await assert.rejects(
    publishRelease({
      client,
      platform: 'android',
      version: '0.2.59',
      build: 61,
      tag: 'android-v0.2.59+61',
      commit: SAMPLE_COMMIT,
      notes: 'Android notes',
      dir: badSigDir,
      verify: async () => ({ versionCode: '61', versionName: '0.2.59' }),
    }),
    /Invalid Sigstore bundle JSON/,
  );
  assert.equal(client.calls.length, 0);

  // Mid-upload failure on formal draft cleans up draft and never creates android-latest
  const okDir = await createArtifactDir(t, 'android');
  const originalUpload = client.uploadAsset.bind(client);
  let failOnce = true;
  client.uploadAsset = async (release, asset) => {
    if (failOnce && asset.name === 'Avalonz.apk.sigstore.json') {
      failOnce = false;
      throw new Error('simulated asset upload timeout');
    }
    return originalUpload(release, asset);
  };

  await assert.rejects(
    publishRelease({
      client,
      platform: 'android',
      version: '0.2.59',
      build: 61,
      tag: 'android-v0.2.59+61',
      commit: SAMPLE_COMMIT,
      notes: 'Android notes',
      dir: okDir,
      verify: async () => ({ versionCode: '61', versionName: '0.2.59' }),
    }),
    /simulated asset upload timeout/,
  );
  assert.equal(client.releases.size, 0);
  assert.equal(client.tags.size, 0);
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

test('createGitHubClient handles pagination, make_latest string, and strips Authorization on cross-origin redirect', async () => {
  const seen = [];
  const fetchImpl = async (url, init = {}) => {
    seen.push({ url, method: init.method, headers: init.headers, body: init.body });
    if (url.includes('/releases?per_page=100&page=1')) {
      return new Response(JSON.stringify([{ id: 1, tag_name: 'windows-v0.2.40' }]), {
        status: 200,
        headers: {
          'content-type': 'application/json',
          link: '<https://api.github.com/repos/Arturia552/avaloon/releases?per_page=100&page=2>; rel="next"',
        },
      });
    }
    if (url.includes('/releases?per_page=100&page=2')) {
      return new Response(JSON.stringify([{ id: 2, tag_name: 'windows-v0.2.41' }]), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    }
    if (url.endsWith('/releases/assets/55')) {
      return new Response(null, {
        status: 302,
        headers: { location: 'https://objects.githubusercontent.com/signed-asset-55' },
      });
    }
    if (url === 'https://objects.githubusercontent.com/signed-asset-55') {
      return new Response('{"ok":true}', { status: 200 });
    }
    if (url.endsWith('/releases/assets/66')) {
      return new Response(null, {
        status: 302,
        headers: { location: 'http://insecure.example/asset' },
      });
    }
    if (init.method === 'POST' && url.endsWith('/releases')) {
      return new Response(JSON.stringify({ id: 9, tag_name: 'windows-v0.2.42', draft: true }), {
        status: 201,
        headers: { 'content-type': 'application/json' },
      });
    }
    return new Response('not found', { status: 404 });
  };

  const client = createGitHubClient({ token: 'ghs_secret_token', fetchImpl });
  const releases = await client.listReleases();
  assert.deepEqual(releases.map(r => r.tag_name), ['windows-v0.2.40', 'windows-v0.2.41']);

  await client.createRelease({
    tag: 'windows-v0.2.42',
    targetCommitish: SAMPLE_COMMIT,
    body: 'notes',
    draft: true,
    makeLatest: false,
  });
  const createReq = seen.find(req => req.method === 'POST');
  assert.equal(JSON.parse(createReq.body).make_latest, 'false');

  const bytes = await client.downloadAsset({ id: 55, name: 'update.json' });
  assert.equal(bytes.toString('utf8'), '{"ok":true}');
  const apiDownloadReq = seen.find(req => req.url.endsWith('/releases/assets/55'));
  const cdnDownloadReq = seen.find(req => req.url === 'https://objects.githubusercontent.com/signed-asset-55');
  assert.equal(apiDownloadReq.headers.Authorization, 'Bearer ghs_secret_token');
  assert.equal(cdnDownloadReq.headers.Authorization, undefined);

  await assert.rejects(
    client.downloadAsset({ id: 66, name: 'update.json' }),
    /Refusing non-HTTPS redirect/,
  );
});

test('release.mjs CLI subcommands detect, patch-android-build, and recheck output valid JSON', async t => {
  const repo = await createTempRepo(t);
  const c0 = repo.git('rev-parse', 'HEAD');
  await repo.write('mobile/nsh.json', `${JSON.stringify({ name: 'Avalonz', version: '0.2.59', build: 60 }, null, 2)}\n`);
  await repo.write('release-notes/android/0.2.59.md', 'Android 0.2.59 CLI test\n');
  const c1 = repo.commit('bump android');

  const env = { ...process.env, GITHUB_TOKEN: '' };
  const detected = JSON.parse(execFileSync(
    process.execPath,
    [releaseScriptPath, 'detect', '--before', c0, '--after', c1, '--platform', 'auto'],
    { cwd: repo.cwd, encoding: 'utf8', env },
  ));
  assert.equal(detected.android.shouldRelease, true);
  assert.equal(detected.android.build, 61);
  assert.equal(detected.android.tag, 'android-v0.2.59+61');
  assert.equal(detected.windows.shouldRelease, false);

  const patched = JSON.parse(execFileSync(
    process.execPath,
    [releaseScriptPath, 'patch-android-build', '61'],
    { cwd: repo.cwd, encoding: 'utf8', env },
  ));
  assert.equal(patched.build, 61);

  const rechecked = JSON.parse(execFileSync(
    process.execPath,
    [releaseScriptPath, 'recheck', '--platform', 'android', '--version', '0.2.59', '--build', '61'],
    { cwd: repo.cwd, encoding: 'utf8', env },
  ));
  assert.equal(rechecked.ok, true);
  assert.equal(rechecked.tag, 'android-v0.2.59+61');
});
