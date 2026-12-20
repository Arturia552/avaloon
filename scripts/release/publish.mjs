import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, statSync } from 'node:fs';
import { readFile, stat } from 'node:fs/promises';
import { extname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import {
  analyzeFormalHistory,
  buildManifest,
  compareVersions,
  formatReleaseTag,
  getPlatformConfig,
  githubApiHeaders,
  isValidVersion,
  listGitHubReleases,
  listGitHubTags,
  loadReleaseConfig,
  manifestUrl,
  parseBuildArg,
  parseFlagArgs,
  parseReleaseTag,
  parseVersion,
  readReleaseNotesFile,
  validateCommitSha,
  validateManifest,
  validateReleaseRecheck,
  validateRepository,
  validBuild,
} from './release.mjs';
import { derivePublicKeyHex, verifyWindowsUpdate } from './windows-signing.mjs';

const DEFAULT_API_BASE = 'https://api.github.com';
const JSON_CONTENT_TYPE = 'application/json; charset=utf-8';
const ARTIFACT_TYPES = {
  '.apk': 'application/vnd.android.package-archive',
  '.exe': 'application/vnd.microsoft.portable-executable',
  '.json': JSON_CONTENT_TYPE,
};

export function compareVersionNames(a, b) {
  const parse = name => {
    const match = /^(\d+(?:\.\d+)*)(?:-(.+))?$/.exec(name);
    if (!match) return null;
    return {
      nums: match[1].split('.').map(Number),
      pre: match[2] ?? null,
    };
  };
  const pa = parse(a);
  const pb = parse(b);
  if (!pa && !pb) return a.localeCompare(b);
  if (!pa) return -1;
  if (!pb) return 1;
  const len = Math.max(pa.nums.length, pb.nums.length);
  for (let i = 0; i < len; i++) {
    const na = pa.nums[i] ?? 0;
    const nb = pb.nums[i] ?? 0;
    if (na !== nb) return na - nb;
  }
  if (pa.pre === pb.pre) return 0;
  if (pa.pre === null) return 1;
  if (pb.pre === null) return -1;
  return pa.pre.localeCompare(pb.pre);
}

export function resolveAndroidSdk(env = process.env) {
  const candidates = [
    env.ANDROID_HOME,
    env.ANDROID_SDK_ROOT,
    env.LOCALAPPDATA ? join(env.LOCALAPPDATA, 'Android', 'Sdk') : '',
  ].filter(Boolean);
  for (const candidate of candidates) {
    if (existsSync(candidate) && statSync(candidate).isDirectory()) return candidate;
  }
  throw new Error('Android SDK not found (set ANDROID_HOME or ANDROID_SDK_ROOT)');
}

export function findAndroidBuildTool(tool, env = process.env, platform = process.platform) {
  const sdk = resolveAndroidSdk(env);
  const root = join(sdk, 'build-tools');
  if (!existsSync(root) || !statSync(root).isDirectory()) {
    throw new Error(`Android build-tools directory not found under ${sdk}`);
  }
  const names = platform === 'win32'
    ? [`${tool}.exe`, `${tool}.bat`, `${tool}.cmd`, tool]
    : [tool];
  const versions = readdirSync(root, { withFileTypes: true })
    .filter(entry => entry.isDirectory())
    .map(entry => entry.name)
    .sort((a, b) => compareVersionNames(b, a));
  for (const version of versions) {
    for (const name of names) {
      const candidate = join(root, version, name);
      if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
    }
  }
  throw new Error(`Android build tool '${tool}' not found in ${root}`);
}

export function runTool(toolPath, args, options = {}) {
  if (process.platform === 'win32' && /\.(bat|cmd)$/i.test(toolPath)) {
    const quote = arg => `"${String(arg).replace(/"/g, '""')}"`;
    const commandLine = `"${[toolPath, ...args].map(quote).join(' ')}"`;
    return execFileSync(process.env.ComSpec || 'cmd.exe', ['/d', '/s', '/c', commandLine], {
      ...options,
      windowsVerbatimArguments: true,
    });
  }
  return execFileSync(toolPath, args, options);
}

export function parseApkBadging(badging) {
  const packageLine = /^package:\s+.+$/m.exec(String(badging ?? ''))?.[0];
  if (!packageLine) {
    throw new Error('APK badging output missing package header');
  }
  const versionCode = /\bversionCode='([^']+)'/.exec(packageLine)?.[1] ?? null;
  const versionName = /\bversionName='([^']+)'/.exec(packageLine)?.[1] ?? null;
  return { versionCode, versionName };
}

export async function verifyInstaller(installerPath, release, notes, env = process.env, run = runTool) {
  if (release.platform === 'windows') {
    let publicKey = env.WINDOWS_UPDATE_PUBLIC_KEY?.trim();
    if (!publicKey && env.WINDOWS_UPDATE_PRIVATE_KEY?.trim()) {
      publicKey = derivePublicKeyHex(env.WINDOWS_UPDATE_PRIVATE_KEY);
    }
    return await verifyWindowsUpdate(installerPath, release.version, notes, publicKey);
  }

  const apksigner = findAndroidBuildTool('apksigner', env);
  run(apksigner, ['verify', '--verbose', installerPath], { encoding: 'utf8', env });

  const aapt2 = findAndroidBuildTool('aapt2', env);
  const badging = run(aapt2, ['dump', 'badging', installerPath], { encoding: 'utf8', env });
  const { versionCode, versionName } = parseApkBadging(badging);
  if (versionCode !== String(release.build)) {
    throw new Error(`APK versionCode ${versionCode ?? '(missing)'} differs from Android build ${release.build}`);
  }
  if (versionName !== release.version) {
    throw new Error(`APK versionName ${versionName ?? '(missing)'} differs from Android version ${release.version}`);
  }
  return { versionCode, versionName };
}

function contentTypeFor(name) {
  return ARTIFACT_TYPES[extname(name).toLowerCase()] ?? 'application/octet-stream';
}

function stripUploadTemplate(uploadUrl) {
  if (typeof uploadUrl !== 'string' || !uploadUrl) {
    throw new Error('GitHub release is missing upload_url');
  }
  return uploadUrl.replace(/\{[^{}]*\}$/, '');
}

export function createGitHubClient({
  repository = loadReleaseConfig().repository,
  token = process.env.GITHUB_TOKEN,
  apiBase = DEFAULT_API_BASE,
  fetchImpl = globalThis.fetch,
} = {}) {
  const repo = validateRepository(repository);
  const base = apiBase.replace(/\/+$/, '');

  function requireToken() {
    if (!token || !String(token).trim()) {
      throw new Error('Missing GITHUB_TOKEN for GitHub Releases API operation');
    }
    return String(token).trim();
  }

  async function apiRequest(method, path, { body, headers, allowNotFound = false, requireAuth = false } = {}) {
    const authToken = requireAuth ? requireToken() : (token?.trim() || undefined);
    const response = await fetchImpl(`${base}${path}`, {
      method,
      headers: githubApiHeaders(authToken, headers),
      ...(body !== undefined ? { body } : {}),
    });
    if (allowNotFound && response.status === 404) return null;
    if (!response.ok) {
      const detail = (await response.text().catch(() => '')).trim();
      throw new Error(`GitHub API ${method} ${path} failed with HTTP ${response.status}${detail ? `: ${detail}` : ''}`);
    }
    if (response.status === 204) return null;
    return await response.json();
  }

  return {
    listReleases() {
      return listGitHubReleases({ repository: repo, token: token?.trim(), apiBase: base, fetchImpl });
    },
    listTags() {
      return listGitHubTags({ repository: repo, token: token?.trim(), apiBase: base, fetchImpl });
    },
    getReleaseByTag(tag) {
      return apiRequest('GET', `/repos/${repo}/releases/tags/${encodeURIComponent(tag)}`, { allowNotFound: true });
    },
    getRelease(releaseId) {
      return apiRequest('GET', `/repos/${repo}/releases/${releaseId}`);
    },
    createRelease({ tag, targetCommitish, name, body, draft = true, prerelease = false, makeLatest = false }) {
      return apiRequest('POST', `/repos/${repo}/releases`, {
        requireAuth: true,
        headers: { 'Content-Type': JSON_CONTENT_TYPE },
        body: JSON.stringify({
          tag_name: tag,
          target_commitish: targetCommitish,
          name: name ?? tag,
          body: body ?? '',
          draft: Boolean(draft),
          prerelease: Boolean(prerelease),
          make_latest: makeLatest ? 'true' : 'false',
        }),
      });
    },
    updateRelease(releaseId, patch) {
      return apiRequest('PATCH', `/repos/${repo}/releases/${releaseId}`, {
        requireAuth: true,
        headers: { 'Content-Type': JSON_CONTENT_TYPE },
        body: JSON.stringify(patch),
      });
    },
    deleteRelease(releaseId) {
      return apiRequest('DELETE', `/repos/${repo}/releases/${releaseId}`, { requireAuth: true });
    },
    async uploadAsset(release, { name, contentType, data }) {
      const authToken = requireToken();
      const buffer = Buffer.isBuffer(data) ? data : Buffer.from(data);
      const uploadBase = stripUploadTemplate(release?.upload_url);
      const url = `${uploadBase}?name=${encodeURIComponent(name)}`;
      const response = await fetchImpl(url, {
        method: 'POST',
        headers: githubApiHeaders(authToken, {
          'Content-Type': contentType || contentTypeFor(name),
          'Content-Length': String(buffer.length),
        }),
        body: buffer,
      });
      if (!response.ok) {
        const detail = (await response.text().catch(() => '')).trim();
        throw new Error(`GitHub asset upload '${name}' failed with HTTP ${response.status}${detail ? `: ${detail}` : ''}`);
      }
      return await response.json();
    },
    deleteAsset(assetId) {
      return apiRequest('DELETE', `/repos/${repo}/releases/assets/${assetId}`, { requireAuth: true });
    },
    async downloadAsset(asset) {
      const assetUrl = asset?.url || (asset?.id ? `${base}/repos/${repo}/releases/assets/${asset.id}` : null);
      if (!assetUrl) throw new Error('Release asset is missing url and id');
      const authToken = token?.trim() || undefined;
      const initialOrigin = new URL(assetUrl).origin;

      let currentUrl = assetUrl;
      let response;
      for (let hop = 0; hop <= 5; hop++) {
        const currentOrigin = new URL(currentUrl).origin;
        const sameOrigin = currentOrigin === initialOrigin;
        const headers = sameOrigin
          ? githubApiHeaders(authToken, { Accept: 'application/octet-stream' })
          : { Accept: 'application/octet-stream', 'User-Agent': 'avalonz-release-scripts' };
        response = await fetchImpl(currentUrl, {
          method: 'GET',
          headers,
          redirect: 'manual',
        });
        if ([301, 302, 303, 307, 308].includes(response.status)) {
          if (hop === 5) {
            throw new Error(`Too many redirects downloading asset '${asset.name ?? asset.id}'`);
          }
          const location = response.headers?.get?.('location');
          if (!location) {
            throw new Error(`GitHub asset download redirect missing Location header (HTTP ${response.status})`);
          }
          const nextUrl = new URL(location, currentUrl);
          if (nextUrl.protocol !== 'https:' && nextUrl.origin !== initialOrigin) {
            throw new Error(`Refusing non-HTTPS redirect for asset '${asset.name ?? asset.id}'`);
          }
          currentUrl = nextUrl.toString();
          continue;
        }
        break;
      }

      if (!response?.ok) {
        const detail = (await response?.text?.().catch(() => ''))?.trim() ?? '';
        throw new Error(`GitHub asset download '${asset.name ?? asset.id}' failed with HTTP ${response?.status}${detail ? `: ${detail}` : ''}`);
      }
      return Buffer.from(await response.arrayBuffer());
    },
  };
}

function assertManifestEqual(actual, expected) {
  const actualJson = JSON.stringify(actual);
  const expectedJson = JSON.stringify(expected);
  if (actualJson !== expectedJson) {
    throw new Error(`Downloaded manifest content does not match expected manifest for ${expected.tag}`);
  }
}

async function readRequiredRegularFile(filePath, label) {
  let info;
  try {
    info = await stat(filePath);
  } catch (error) {
    if (error?.code === 'ENOENT') {
      throw new Error(`Missing release artifact (${label}): ${filePath}`, { cause: error });
    }
    throw error;
  }
  if (!info.isFile() || info.size === 0) {
    throw new Error(`Release artifact (${label}) is empty or not a regular file: ${filePath}`);
  }
  return await readFile(filePath);
}

async function loadLocalArtifacts(dir, platformCfg) {
  const installerPath = join(dir, platformCfg.installer);
  const sigstorePath = join(dir, platformCfg.sigstoreBundle);

  const installerData = await readRequiredRegularFile(installerPath, platformCfg.installer);
  const sigstoreData = await readRequiredRegularFile(sigstorePath, platformCfg.sigstoreBundle);

  let parsedBundle;
  try {
    parsedBundle = JSON.parse(sigstoreData.toString('utf8'));
  } catch (error) {
    throw new Error(`Invalid Sigstore bundle JSON in ${sigstorePath}`, { cause: error });
  }
  if (!parsedBundle || typeof parsedBundle !== 'object' || Array.isArray(parsedBundle)) {
    throw new Error(`Sigstore bundle must be a JSON object: ${sigstorePath}`);
  }

  return { installerPath, installerData, sigstorePath, sigstoreData };
}

function assertAssetComplete(release, name, expectedSize) {
  const asset = (release?.assets ?? []).find(entry => entry.name === name);
  if (!asset) {
    throw new Error(`Release ${release?.tag_name ?? release?.id} is missing uploaded asset: ${name}`);
  }
  if (expectedSize !== undefined && asset.size !== expectedSize) {
    throw new Error(`Release asset ${name} size ${asset.size} differs from expected ${expectedSize}`);
  }
  if (!asset.size || asset.size <= 0) {
    throw new Error(`Release asset ${name} is empty`);
  }
  if (asset.state && asset.state !== 'uploaded') {
    throw new Error(`Release asset ${name} has incomplete state: ${asset.state}`);
  }
  return asset;
}

export async function updateFixedManifest({
  client,
  platform,
  manifest,
  commit,
  allowSame = false,
  allowRepairCorrupted = false,
  config = loadReleaseConfig(),
}) {
  validateManifest(manifest, platform, config);
  const pCfg = getPlatformConfig(platform, config);
  const latestTag = pCfg.latestTag;
  const manifestAssetName = pCfg.manifestAsset;
  const newBytes = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, 'utf8');

  let latestRelease = await client.getReleaseByTag(latestTag);
  if (!latestRelease) {
    const targetCommit = String(commit || manifest.commit || '').trim();
    if (!targetCommit) {
      throw new Error(`Missing target commit for creating fixed manifest release ${latestTag}`);
    }
    latestRelease = await client.createRelease({
      tag: latestTag,
      targetCommitish: targetCommit,
      name: `${platform === 'windows' ? 'Windows' : 'Android'} Latest`,
      body: `Fixed update manifest channel for ${platform}.`,
      draft: false,
      prerelease: false,
      makeLatest: false,
    });
  } else {
    latestRelease = await client.getRelease(latestRelease.id);
  }

  const oldAsset = (latestRelease.assets ?? []).find(entry => entry.name === manifestAssetName) ?? null;
  let oldBytes = null;

  if (oldAsset) {
    oldBytes = await client.downloadAsset(oldAsset);
    let oldManifest = null;
    try {
      oldManifest = JSON.parse(oldBytes.toString('utf8'));
    } catch (error) {
      if (!allowRepairCorrupted) {
        throw new Error(
          `Existing ${latestTag}/${manifestAssetName} is invalid JSON; run rebuild-manifest to recover`,
          { cause: error },
        );
      }
    }

    if (oldManifest && typeof oldManifest === 'object' && !Array.isArray(oldManifest)) {
      if (isValidVersion(oldManifest.version)) {
        const cmp = compareVersions(manifest.version, oldManifest.version);
        if (cmp < 0) {
          throw new Error(
            `Refusing to downgrade ${latestTag} manifest from ${oldManifest.version} to ${manifest.version}`,
          );
        }
        if (cmp === 0 && !allowSame) {
          throw new Error(
            `Fixed manifest ${latestTag} is already at version ${oldManifest.version}`,
          );
        }
      }
      if (platform === 'android' && validBuild(oldManifest.build)) {
        if (manifest.build < oldManifest.build) {
          throw new Error(
            `Refusing to downgrade ${latestTag} Android build from ${oldManifest.build} to ${manifest.build}`,
          );
        }
        if (manifest.build === oldManifest.build && !allowSame) {
          throw new Error(
            `Fixed manifest ${latestTag} is already at Android build ${oldManifest.build}`,
          );
        }
      }
    }

    // Delete the backed-up asset outside the rollback try/catch so a concurrent replacement
    // (404 on oldAsset.id) never triggers rollback over another job's newer manifest.
    await client.deleteAsset(oldAsset.id);
  }

  try {
    await client.uploadAsset(latestRelease, {
      name: manifestAssetName,
      contentType: JSON_CONTENT_TYPE,
      data: newBytes,
    });
    const refreshed = await client.getRelease(latestRelease.id);
    const verifiedAsset = assertAssetComplete(refreshed, manifestAssetName, newBytes.length);
    const downloaded = await client.downloadAsset(verifiedAsset);
    const parsedDownloaded = JSON.parse(downloaded.toString('utf8'));
    assertManifestEqual(parsedDownloaded, manifest);
  } catch (updateError) {
    if (oldBytes) {
      try {
        const currentLatest = await client.getRelease(latestRelease.id);
        for (const asset of (currentLatest.assets ?? []).filter(entry => entry.name === manifestAssetName)) {
          await client.deleteAsset(asset.id);
        }
        await client.uploadAsset(currentLatest, {
          name: manifestAssetName,
          contentType: JSON_CONTENT_TYPE,
          data: oldBytes,
        });
      } catch (rollbackError) {
        throw new Error(
          `Failed to update ${latestTag} (${updateError.message}); rollback of previous manifest also failed (${rollbackError.message}). Run rebuild-manifest to recover.`,
          { cause: updateError },
        );
      }
      throw new Error(
        `Failed to update ${latestTag} (${updateError.message}); previous manifest restored and formal release ${manifest.tag} preserved.`,
        { cause: updateError },
      );
    }
    throw updateError;
  }

  return {
    latestTag,
    releaseId: latestRelease.id,
    manifestUrl: manifestUrl(platform, config),
    manifest,
  };
}

export async function publishRelease({
  client,
  platform,
  version,
  build,
  tag,
  commit,
  notesFile,
  notes,
  dir,
  verify = verifyInstaller,
  config = loadReleaseConfig(),
  env = process.env,
}) {
  const pCfg = getPlatformConfig(platform, config);
  parseVersion(version);
  const normalizedCommit = validateCommitSha(commit);

  const hasBuild = build !== undefined && build !== null && build !== '';
  const parsedBuild = platform === 'android'
    ? parseBuildArg(build)
    : (hasBuild ? (() => { throw new Error('Windows publish does not accept --build'); })() : undefined);

  const expectedTag = formatReleaseTag(platform, version, parsedBuild, config);
  if (tag !== expectedTag) {
    throw new Error(`Release tag ${tag} does not match expected tag ${expectedTag}`);
  }
  if (!dir) throw new Error('Missing --dir for publish');

  const resolvedNotes = notes !== undefined
    ? (() => {
      const text = String(notes).replace(/\r\n/g, '\n').trim();
      if (!text) throw new Error('Release notes cannot be empty');
      return text;
    })()
    : await readReleaseNotesFile(notesFile);

  const { installerPath, installerData, sigstoreData } = await loadLocalArtifacts(dir, pCfg);

  const verification = await verify(
    installerPath,
    { platform, version, build: parsedBuild, tag: expectedTag },
    resolvedNotes,
    env,
  );

  const manifest = buildManifest({
    platform,
    version,
    build: parsedBuild,
    tag: expectedTag,
    commit: normalizedCommit,
    notes: resolvedNotes,
    sha256: platform === 'windows' ? verification?.sha256 : undefined,
    signature: platform === 'windows' ? verification?.signature : undefined,
    config,
  });
  const manifestBytes = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, 'utf8');

  const [remoteTags, remoteReleases] = await Promise.all([
    client.listTags(),
    client.listReleases(),
  ]);
  validateReleaseRecheck({
    platform,
    version,
    build: parsedBuild,
    tags: remoteTags,
    releases: remoteReleases,
    config,
  });

  // Clean up any stale unpublished draft for this tag left behind by an interrupted attempt.
  for (const staleDraft of remoteReleases.filter(r => r.draft && r.tag_name === expectedTag)) {
    await client.deleteRelease(staleDraft.id);
  }

  const draftRelease = await client.createRelease({
    tag: expectedTag,
    targetCommitish: normalizedCommit,
    name: expectedTag,
    body: resolvedNotes,
    draft: true,
    prerelease: false,
    makeLatest: false,
  });

  let publishedRelease;
  try {
    const assetsToUpload = [
      { name: pCfg.installer, contentType: contentTypeFor(pCfg.installer), data: installerData },
      { name: pCfg.sigstoreBundle, contentType: JSON_CONTENT_TYPE, data: sigstoreData },
      { name: pCfg.manifestAsset, contentType: JSON_CONTENT_TYPE, data: manifestBytes },
    ];
    for (const asset of assetsToUpload) {
      await client.uploadAsset(draftRelease, asset);
    }

    const refreshedDraft = await client.getRelease(draftRelease.id);
    for (const asset of assetsToUpload) {
      assertAssetComplete(refreshedDraft, asset.name, asset.data.length);
    }
    const uploadedManifestAsset = assertAssetComplete(refreshedDraft, pCfg.manifestAsset, manifestBytes.length);
    const downloadedManifestBytes = await client.downloadAsset(uploadedManifestAsset);
    assertManifestEqual(JSON.parse(downloadedManifestBytes.toString('utf8')), manifest);

    publishedRelease = await client.updateRelease(draftRelease.id, {
      draft: false,
      make_latest: 'false',
    });
    if (publishedRelease.draft) {
      throw new Error(`Formal release ${expectedTag} remained in draft state after publish`);
    }
  } catch (error) {
    if (!publishedRelease || publishedRelease.draft) {
      try {
        await client.deleteRelease(draftRelease.id);
      } catch {
        // Preserve original release failure error.
      }
    }
    throw error;
  }

  const latestUpdate = await updateFixedManifest({
    client,
    platform,
    manifest,
    commit: normalizedCommit,
    allowSame: false,
    allowRepairCorrupted: false,
    config,
  });

  return {
    published: true,
    platform,
    version,
    ...(platform === 'android' ? { build: parsedBuild } : {}),
    tag: expectedTag,
    commit: normalizedCommit,
    releaseId: publishedRelease.id,
    latestTag: latestUpdate.latestTag,
    manifestUrl: latestUpdate.manifestUrl,
    manifest,
  };
}

export async function rebuildManifest({
  client,
  platform,
  tag,
  config = loadReleaseConfig(),
}) {
  const pCfg = getPlatformConfig(platform, config);
  const [remoteTags, remoteReleases] = await Promise.all([
    client.listTags(),
    client.listReleases(),
  ]);

  let targetTag = tag?.trim() || null;
  let parsedTag;
  if (targetTag) {
    parsedTag = parseReleaseTag(targetTag, config);
    if (parsedTag.platform !== platform) {
      throw new Error(`Tag ${targetTag} belongs to ${parsedTag.platform}, not ${platform}`);
    }
  } else {
    const history = analyzeFormalHistory({ tags: remoteTags, releases: remoteReleases, config });
    const latest = history[platform].latest;
    if (!latest) {
      throw new Error(`No formal ${platform} release found to rebuild manifest from`);
    }
    parsedTag = latest;
    targetTag = latest.tag;
  }

  let formalRelease = remoteReleases.find(r => r.tag_name === targetTag && !r.draft && !r.prerelease) ?? null;
  if (!formalRelease) {
    const byTag = await client.getReleaseByTag(targetTag);
    if (byTag && !byTag.draft && !byTag.prerelease) formalRelease = byTag;
  }
  if (!formalRelease) {
    throw new Error(`Published formal release not found for tag ${targetTag}`);
  }
  formalRelease = await client.getRelease(formalRelease.id);

  assertAssetComplete(formalRelease, pCfg.installer);
  assertAssetComplete(formalRelease, pCfg.sigstoreBundle);
  const manifestAsset = assertAssetComplete(formalRelease, pCfg.manifestAsset);

  const manifestBytes = await client.downloadAsset(manifestAsset);
  const manifest = validateManifest(JSON.parse(manifestBytes.toString('utf8')), platform, config);
  if (manifest.tag !== targetTag || manifest.version !== parsedTag.version) {
    throw new Error(`Archived manifest in ${targetTag} does not match release tag metadata`);
  }
  if (platform === 'android' && manifest.build !== parsedTag.build) {
    throw new Error(`Archived manifest build ${manifest.build} differs from tag build ${parsedTag.build}`);
  }

  const latestUpdate = await updateFixedManifest({
    client,
    platform,
    manifest,
    commit: manifest.commit || formalRelease.target_commitish,
    allowSame: true,
    allowRepairCorrupted: true,
    config,
  });

  return {
    rebuilt: true,
    platform,
    sourceTag: targetTag,
    latestTag: latestUpdate.latestTag,
    manifestUrl: latestUpdate.manifestUrl,
    manifest,
  };
}

async function runCli(argv) {
  const [command, ...rest] = argv;
  const config = loadReleaseConfig();
  const client = createGitHubClient({ repository: config.repository, token: process.env.GITHUB_TOKEN });

  if (command === 'publish') {
    const { flags, positionals } = parseFlagArgs(
      rest,
      ['platform', 'version', 'tag', 'commit', 'notes-file', 'dir', 'build'],
    );
    if (
      positionals.length
      || !flags.platform
      || !flags.version
      || !flags.tag
      || !flags.commit
      || !flags['notes-file']
      || !flags.dir
    ) {
      throw new Error(
        'Usage: node scripts/release/publish.mjs publish --platform <windows|android> --version <ver> --tag <tag> --commit <sha> --notes-file <path> --dir <distDir> [--build <num>]',
      );
    }
    const result = await publishRelease({
      client,
      platform: flags.platform,
      version: flags.version,
      build: flags.build,
      tag: flags.tag,
      commit: flags.commit,
      notesFile: resolve(flags['notes-file']),
      dir: resolve(flags.dir),
      config,
    });
    console.log(JSON.stringify(result, null, 2));
    return;
  }

  if (command === 'rebuild-manifest') {
    const { flags, positionals } = parseFlagArgs(rest, ['platform', 'tag']);
    if (positionals.length || !flags.platform) {
      throw new Error(
        'Usage: node scripts/release/publish.mjs rebuild-manifest --platform <windows|android> [--tag <formalTag>]',
      );
    }
    const result = await rebuildManifest({
      client,
      platform: flags.platform,
      tag: flags.tag,
      config,
    });
    console.log(JSON.stringify(result, null, 2));
    return;
  }

  throw new Error('Expected publish or rebuild-manifest');
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  await runCli(process.argv.slice(2));
}
