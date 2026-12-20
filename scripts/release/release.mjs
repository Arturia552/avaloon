import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { readFile, writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

export const PLATFORMS = ['windows', 'android'];
export const ZERO_SHA = '0000000000000000000000000000000000000000';

const DEFAULT_API_BASE = 'https://api.github.com';
const defaultConfig = JSON.parse(readFileSync(new URL('./config.json', import.meta.url), 'utf8'));

function escapeRegExp(value) {
  return String(value).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

export function loadReleaseConfig() {
  return structuredClone(defaultConfig);
}

export function validateRepository(repository) {
  if (typeof repository !== 'string' || !/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repository)) {
    throw new Error(`Invalid GitHub repository: ${repository}`);
  }
  return repository;
}

export function getPlatformConfig(platform, config = defaultConfig) {
  if (!PLATFORMS.includes(platform)) {
    throw new Error(`Invalid release platform: ${platform}`);
  }
  const entry = config?.platforms?.[platform];
  if (!entry) throw new Error(`Missing release configuration for platform: ${platform}`);
  return entry;
}

export function parseVersion(version) {
  if (typeof version !== 'string' || !/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version)) {
    throw new Error(`Invalid release version: ${version}`);
  }
  return version.split('.').map(BigInt);
}

export function isValidVersion(version) {
  try {
    parseVersion(version);
    return true;
  } catch {
    return false;
  }
}

export function compareVersions(a, b) {
  const left = parseVersion(a);
  const right = parseVersion(b);
  for (let i = 0; i < 3; i++) {
    if (left[i] < right[i]) return -1;
    if (left[i] > right[i]) return 1;
  }
  return 0;
}

export function validBuild(build) {
  return Number.isInteger(build) && build > 0 && build <= 0x7fffffff;
}

export function parseBuildArg(raw) {
  if (typeof raw === 'number') {
    if (validBuild(raw)) return raw;
    throw new Error(`Invalid Android build: ${raw}`);
  }
  if (typeof raw === 'string' && /^[1-9]\d*$/.test(raw)) {
    const parsed = Number(raw);
    if (validBuild(parsed) && String(parsed) === raw) return parsed;
  }
  throw new Error(`Invalid Android build: ${raw}`);
}

export function formatReleaseTag(platform, version, build, config = defaultConfig) {
  const platformCfg = getPlatformConfig(platform, config);
  parseVersion(version);
  if (platform === 'windows') {
    if (build !== undefined && build !== null) {
      throw new Error('Windows releases do not accept a build number');
    }
    return `${platformCfg.tagPrefix}${version}`;
  }
  const parsedBuild = parseBuildArg(build);
  return `${platformCfg.tagPrefix}${version}+${parsedBuild}`;
}

export function parseFormalReleaseTag(tag, config = defaultConfig) {
  if (typeof tag !== 'string' || !tag) return null;
  const winCfg = getPlatformConfig('windows', config);
  const andCfg = getPlatformConfig('android', config);
  if (tag === winCfg.latestTag || tag === andCfg.latestTag || tag.endsWith('-latest')) {
    return null;
  }

  const winPattern = new RegExp(`^${escapeRegExp(winCfg.tagPrefix)}((?:0|[1-9]\\d*)\\.(?:0|[1-9]\\d*)\\.(?:0|[1-9]\\d*))$`);
  const winMatch = winPattern.exec(tag);
  if (winMatch) {
    return { platform: 'windows', version: winMatch[1], tag };
  }

  const andPattern = new RegExp(`^${escapeRegExp(andCfg.tagPrefix)}((?:0|[1-9]\\d*)\\.(?:0|[1-9]\\d*)\\.(?:0|[1-9]\\d*))\\+([1-9]\\d*)$`);
  const andMatch = andPattern.exec(tag);
  if (andMatch) {
    const build = Number(andMatch[2]);
    if (!validBuild(build) || String(build) !== andMatch[2]) return null;
    return { platform: 'android', version: andMatch[1], build, tag };
  }

  return null;
}

export function parseReleaseTag(tag, config = defaultConfig) {
  const parsed = parseFormalReleaseTag(tag, config);
  if (!parsed) throw new Error(`Invalid formal release tag: ${tag}`);
  return parsed;
}

export function releaseAssetUrl(tag, assetName, config = defaultConfig) {
  const repository = validateRepository(config.repository);
  if (typeof tag !== 'string' || !tag) throw new Error('Missing release tag');
  if (typeof assetName !== 'string' || !assetName) throw new Error('Missing release asset name');
  return `https://github.com/${repository}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(assetName)}`;
}

export function manifestUrl(platform, config = defaultConfig) {
  const platformCfg = getPlatformConfig(platform, config);
  return releaseAssetUrl(platformCfg.latestTag, platformCfg.manifestAsset, config);
}

export function releaseNotesPath(platform, version, config = defaultConfig) {
  const platformCfg = getPlatformConfig(platform, config);
  parseVersion(version);
  return `${platformCfg.notesDir}/${version}.md`;
}

export function normalizeReleaseNotes(raw) {
  return String(raw ?? '').replace(/\r\n/g, '\n').trim();
}

export async function readReleaseNotesFile(filePath) {
  if (typeof filePath !== 'string' || !filePath.trim()) {
    throw new Error('Missing release notes file path');
  }
  let raw;
  try {
    raw = await readFile(filePath, 'utf8');
  } catch (error) {
    if (error?.code === 'ENOENT') {
      throw new Error(`Missing release notes file: ${filePath}`, { cause: error });
    }
    throw error;
  }
  const normalized = normalizeReleaseNotes(raw);
  if (!normalized) {
    throw new Error(`Release notes file is empty: ${filePath}`);
  }
  return normalized;
}

export function validateCommitSha(commit) {
  if (typeof commit !== 'string' || !/^[0-9a-f]{40}$/i.test(commit)) {
    throw new Error(`Invalid commit SHA: ${commit}`);
  }
  return commit.toLowerCase();
}

export function buildManifest({
  platform,
  version,
  build,
  tag,
  commit,
  notes,
  sha256,
  signature,
  config = defaultConfig,
}) {
  const platformCfg = getPlatformConfig(platform, config);
  parseVersion(version);
  const normalizedCommit = validateCommitSha(commit);
  const normalizedNotes = normalizeReleaseNotes(notes);
  if (!normalizedNotes) throw new Error(`Missing release notes for ${platform} ${version}`);

  const parsedBuild = platform === 'android' ? parseBuildArg(build) : undefined;
  if (platform === 'windows' && build !== undefined && build !== null) {
    throw new Error('Windows manifest does not accept a build number');
  }

  const expectedTag = formatReleaseTag(platform, version, parsedBuild, config);
  if (tag !== undefined && tag !== expectedTag) {
    throw new Error(`Release tag ${tag} does not match expected tag ${expectedTag}`);
  }

  const installer = platformCfg.installer;
  const url = releaseAssetUrl(expectedTag, installer, config);

  if (platform === 'windows') {
    if (typeof sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(sha256)) {
      throw new Error('Invalid Windows installer sha256');
    }
    if (typeof signature !== 'string' || !/^[0-9a-f]{128}$/.test(signature)) {
      throw new Error('Invalid Windows update signature');
    }
    return {
      platform: 'windows',
      version,
      tag: expectedTag,
      commit: normalizedCommit,
      installer,
      url,
      notes: normalizedNotes,
      sha256,
      signature,
    };
  }

  return {
    platform: 'android',
    version,
    build: parsedBuild,
    tag: expectedTag,
    commit: normalizedCommit,
    installer,
    url,
    notes: normalizedNotes,
  };
}

export function validateManifest(manifest, expectedPlatform, config = defaultConfig) {
  if (!manifest || typeof manifest !== 'object' || Array.isArray(manifest)) {
    throw new Error('Invalid update manifest: expected JSON object');
  }
  const platform = expectedPlatform ?? manifest.platform;
  const platformCfg = getPlatformConfig(platform, config);
  if (manifest.platform !== platform) {
    throw new Error(`Manifest platform ${manifest.platform} does not match ${platform}`);
  }
  parseVersion(manifest.version);
  const parsedTag = parseReleaseTag(manifest.tag, config);
  if (parsedTag.platform !== platform) {
    throw new Error(`Manifest tag ${manifest.tag} does not match platform ${platform}`);
  }
  if (parsedTag.version !== manifest.version) {
    throw new Error(`Manifest tag ${manifest.tag} version differs from ${manifest.version}`);
  }
  if (manifest.commit !== undefined) validateCommitSha(manifest.commit);
  if (manifest.installer !== undefined && manifest.installer !== platformCfg.installer) {
    throw new Error(`Manifest installer ${manifest.installer} differs from ${platformCfg.installer}`);
  }
  const expectedUrl = releaseAssetUrl(manifest.tag, platformCfg.installer, config);
  if (manifest.url !== expectedUrl) {
    throw new Error(`Manifest URL ${manifest.url} does not match expected ${expectedUrl}`);
  }
  if (typeof manifest.notes !== 'string' || !manifest.notes.trim()) {
    throw new Error(`Manifest for ${manifest.tag} is missing release notes`);
  }

  if (platform === 'windows') {
    if (manifest.build !== undefined) {
      throw new Error('Windows manifest must not contain build');
    }
    if (typeof manifest.sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(manifest.sha256)) {
      throw new Error('Invalid Windows manifest sha256');
    }
    if (typeof manifest.signature !== 'string' || !/^[0-9a-f]{128}$/.test(manifest.signature)) {
      throw new Error('Invalid Windows manifest signature');
    }
  } else {
    if (!validBuild(manifest.build) || manifest.build !== parsedTag.build) {
      throw new Error(`Android manifest build ${manifest.build} does not match tag ${manifest.tag}`);
    }
  }
  return manifest;
}

export function analyzeFormalHistory({ tags = [], releases = [], config = defaultConfig } = {}) {
  const baselineBuild = config.androidBaselineBuild ?? 0;
  if (!Number.isInteger(baselineBuild) || baselineBuild < 0 || baselineBuild >= 0x7fffffff) {
    throw new Error(`Invalid androidBaselineBuild in config: ${baselineBuild}`);
  }

  const nonFormalTags = new Set();
  const publishedReleaseTags = new Set();
  const allNonDraftReleaseTags = new Set();

  for (const release of releases) {
    if (!release?.tag_name) continue;
    if (release.draft || release.prerelease) {
      nonFormalTags.add(release.tag_name);
    } else {
      publishedReleaseTags.add(release.tag_name);
    }
    if (!release.draft) {
      allNonDraftReleaseTags.add(release.tag_name);
    }
  }

  const existingTags = new Set([...tags, ...allNonDraftReleaseTags]);
  const candidateTags = new Set([...tags, ...publishedReleaseTags]);

  const byPlatform = { windows: [], android: [] };
  for (const tag of candidateTags) {
    if (nonFormalTags.has(tag)) continue;
    const parsed = parseFormalReleaseTag(tag, config);
    if (!parsed) continue;
    byPlatform[parsed.platform].push(parsed);
  }

  byPlatform.windows.sort((a, b) => compareVersions(a.version, b.version));
  byPlatform.android.sort((a, b) => compareVersions(a.version, b.version) || a.build - b.build);

  const maxBuild = byPlatform.android.reduce((max, entry) => Math.max(max, entry.build), 0);
  const effectiveBaseBuild = Math.max(maxBuild, baselineBuild);
  const nextBuild = effectiveBaseBuild + 1;
  if (!validBuild(nextBuild)) {
    throw new Error(`Computed Android build ${nextBuild} exceeds valid range`);
  }

  return {
    windows: {
      entries: byPlatform.windows,
      latest: byPlatform.windows.at(-1) ?? null,
      versions: new Set(byPlatform.windows.map(entry => entry.version)),
      tags: new Set(byPlatform.windows.map(entry => entry.tag)),
    },
    android: {
      entries: byPlatform.android,
      latest: byPlatform.android.at(-1) ?? null,
      versions: new Set(byPlatform.android.map(entry => entry.version)),
      tags: new Set(byPlatform.android.map(entry => entry.tag)),
      builds: new Set(byPlatform.android.map(entry => entry.build)),
      maxBuild,
      baselineBuild,
      effectiveBaseBuild,
      nextBuild,
    },
    existingTags,
  };
}

export function githubApiHeaders(token, extra = {}) {
  return {
    Accept: 'application/vnd.github+json',
    'X-GitHub-Api-Version': '2022-11-28',
    'User-Agent': 'avalonz-release-scripts',
    ...(token ? { Authorization: `Bearer ${token}` } : {}),
    ...extra,
  };
}

function parseNextLink(linkHeader) {
  if (!linkHeader) return null;
  for (const part of linkHeader.split(',')) {
    const match = /<([^>]+)>\s*;\s*rel="next"/.exec(part.trim());
    if (match) return match[1];
  }
  return null;
}

export async function fetchGitHubPaginated(initialUrl, { token, fetchImpl = globalThis.fetch } = {}) {
  const items = [];
  let url = initialUrl;
  let page = 1;

  while (url) {
    const response = await fetchImpl(url, {
      method: 'GET',
      headers: githubApiHeaders(token),
    });
    if (!response.ok) {
      const detail = (await response.text().catch(() => '')).trim();
      throw new Error(`GitHub API GET ${new URL(url).pathname} failed with HTTP ${response.status}${detail ? `: ${detail}` : ''}`);
    }
    const batch = await response.json();
    if (!Array.isArray(batch)) {
      throw new Error(`GitHub API GET ${new URL(url).pathname} returned non-array response`);
    }
    items.push(...batch);
    const linkHeader = response.headers?.get?.('link') ?? null;
    if (linkHeader !== null) {
      url = parseNextLink(linkHeader);
    } else if (batch.length < 100) {
      url = null;
    } else {
      page += 1;
      const next = new URL(initialUrl);
      next.searchParams.set('page', String(page));
      url = next.toString();
    }
  }
  return items;
}

export async function listGitHubReleases({
  repository = defaultConfig.repository,
  token,
  apiBase = DEFAULT_API_BASE,
  fetchImpl = globalThis.fetch,
} = {}) {
  const repo = validateRepository(repository);
  const base = apiBase.replace(/\/+$/, '');
  return fetchGitHubPaginated(`${base}/repos/${repo}/releases?per_page=100&page=1`, { token, fetchImpl });
}

export async function listGitHubTags({
  repository = defaultConfig.repository,
  token,
  apiBase = DEFAULT_API_BASE,
  fetchImpl = globalThis.fetch,
} = {}) {
  const repo = validateRepository(repository);
  const base = apiBase.replace(/\/+$/, '');
  const raw = await fetchGitHubPaginated(`${base}/repos/${repo}/tags?per_page=100&page=1`, { token, fetchImpl });
  return raw.map(item => item?.name).filter(Boolean);
}

function gitExec(args, cwd) {
  return execFileSync('git', args, {
    cwd,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}

export function resolveGitCommit(ref, cwd) {
  return gitExec(['rev-parse', '--verify', `${ref}^{commit}`], cwd).trim();
}

export function readGitFileAtCommit(commit, relPath, cwd) {
  const normalizedPath = relPath.replace(/\\/g, '/');
  const tree = gitExec(['ls-tree', commit, '--', normalizedPath], cwd).trim();
  if (!tree || !/^\d+\s+blob\s+/.test(tree)) return null;
  return gitExec(['show', `${commit}:${normalizedPath}`], cwd);
}

export function listGitChangedFiles(before, after, cwd) {
  const output = gitExec(
    ['-c', 'core.quotepath=false', 'diff', '--name-only', '--diff-filter=ACMR', before, after],
    cwd,
  );
  return new Set(output.split(/\r?\n/).map(line => line.trim()).filter(Boolean));
}

export function listLocalGitTags(cwd) {
  const output = gitExec(['tag', '-l'], cwd);
  return output.split(/\r?\n/).map(line => line.trim()).filter(Boolean);
}

export function parseLsRemoteTags(output) {
  const tags = new Set();
  for (const line of String(output ?? '').split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const match = /\srefs\/tags\/([^\s^]+)(?:\^\{\})?$/.exec(trimmed);
    if (match) tags.add(match[1]);
  }
  return [...tags];
}

export function hasGitRemote(remote, cwd) {
  const remotes = gitExec(['remote'], cwd).split(/\r?\n/).map(line => line.trim()).filter(Boolean);
  return remotes.includes(remote);
}

export function listRemoteGitTags(remote, cwd) {
  const output = gitExec(['ls-remote', '--tags', remote], cwd);
  return parseLsRemoteTags(output);
}

async function loadRemoteState({ cwd, config, token, remote = 'origin', preferRemote = false, fetchImpl = globalThis.fetch }) {
  let gitTags = [];
  if (hasGitRemote(remote, cwd) && (preferRemote || Boolean(token))) {
    gitTags = listRemoteGitTags(remote, cwd);
  } else {
    gitTags = listLocalGitTags(cwd);
  }

  let releases = [];
  let apiTags = [];
  if (token) {
    [releases, apiTags] = await Promise.all([
      listGitHubReleases({ repository: config.repository, token, fetchImpl }),
      listGitHubTags({ repository: config.repository, token, fetchImpl }),
    ]);
  }
  return {
    tags: [...new Set([...gitTags, ...apiTags])],
    releases,
  };
}

function assertVersionMonotonic(platform, version, history) {
  const platformHistory = history[platform];
  if (platformHistory.versions.has(version)) {
    throw new Error(`Duplicate release version for ${platform}: ${version}`);
  }
  if (platformHistory.latest) {
    const cmp = compareVersions(version, platformHistory.latest.version);
    if (cmp < 0) {
      throw new Error(`Refusing downgrade for ${platform}: ${version} < ${platformHistory.latest.version}`);
    }
    if (cmp === 0) {
      throw new Error(`Duplicate release version for ${platform}: ${version}`);
    }
  }
}

export async function detectReleases({
  before,
  after = 'HEAD',
  platform = 'auto',
  cwd = process.cwd(),
  config = loadReleaseConfig(),
  tags,
  releases,
  token = process.env.GITHUB_TOKEN,
  remote = 'origin',
  fetchImpl = globalThis.fetch,
} = {}) {
  const platformFilter = (platform || 'auto').trim();
  if (!['auto', 'windows', 'android', 'all'].includes(platformFilter)) {
    throw new Error(`Invalid --platform option: ${platformFilter}`);
  }

  const afterRef = (after || 'HEAD').trim() || 'HEAD';
  const afterCommit = resolveGitCommit(afterRef, cwd);

  const rawBefore = typeof before === 'string' ? before.trim() : '';
  const isZeroBefore = rawBefore === ZERO_SHA;
  const beforeCommit = rawBefore && !isZeroBefore ? resolveGitCommit(rawBefore, cwd) : null;

  const changedFiles = beforeCommit ? listGitChangedFiles(beforeCommit, afterCommit, cwd) : new Set();

  let resolvedTags = tags;
  let resolvedReleases = releases;
  if (resolvedTags === undefined || resolvedReleases === undefined) {
    const loaded = await loadRemoteState({ cwd, config, token, remote, preferRemote: false, fetchImpl });
    if (resolvedTags === undefined) resolvedTags = loaded.tags;
    if (resolvedReleases === undefined) resolvedReleases = loaded.releases;
  }

  const history = analyzeFormalHistory({ tags: resolvedTags, releases: resolvedReleases, config });
  const decisions = {};

  for (const currentPlatform of PLATFORMS) {
    const pCfg = getPlatformConfig(currentPlatform, config);
    const pHistory = history[currentPlatform];
    const afterRaw = readGitFileAtCommit(afterCommit, pCfg.versionFile, cwd);
    if (afterRaw === null) {
      throw new Error(`Missing version config ${pCfg.versionFile} at ${afterCommit}`);
    }
    const afterConfig = JSON.parse(afterRaw);
    const afterVersion = afterConfig?.version;

    let beforeVersion = null;
    if (beforeCommit) {
      const beforeRaw = readGitFileAtCommit(beforeCommit, pCfg.versionFile, cwd);
      if (beforeRaw !== null) {
        beforeVersion = JSON.parse(beforeRaw)?.version ?? null;
      }
    }

    const validAfterVersion = isValidVersion(afterVersion);
    const candidateNotesPath = validAfterVersion ? releaseNotesPath(currentPlatform, afterVersion, config) : null;

    const baseInfo = {
      platform: currentPlatform,
      version: typeof afterVersion === 'string' ? afterVersion : null,
      previousVersion: typeof beforeVersion === 'string' ? beforeVersion : null,
      latestPublishedVersion: pHistory.latest?.version ?? null,
      latestPublishedTag: pHistory.latest?.tag ?? null,
      ...(currentPlatform === 'android' ? { latestPublishedBuild: pHistory.effectiveBaseBuild } : {}),
      latestTag: pCfg.latestTag,
      notesPath: candidateNotesPath,
      commit: afterCommit,
    };

    const skipped = reason => ({
      ...baseInfo,
      shouldRelease: false,
      status: 'skipped',
      trigger: null,
      reason,
      pauseReason: null,
      ...(currentPlatform === 'android' ? { build: null } : {}),
      tag: null,
    });

    if (platformFilter !== 'auto' && platformFilter !== 'all' && platformFilter !== currentPlatform) {
      decisions[currentPlatform] = skipped('platform-not-selected');
      continue;
    }

    if (isZeroBefore && platformFilter === 'auto') {
      decisions[currentPlatform] = skipped('initial-push');
      continue;
    }

    const isExplicit = platformFilter !== 'auto';
    let trigger = null;

    if (isExplicit) {
      parseVersion(afterVersion);
      if (
        beforeCommit
        && beforeVersion !== null
        && beforeVersion !== afterVersion
        && isValidVersion(beforeVersion)
        && compareVersions(afterVersion, beforeVersion) < 0
      ) {
        throw new Error(`Refusing downgrade for ${currentPlatform}: ${beforeVersion} -> ${afterVersion}`);
      }
      assertVersionMonotonic(currentPlatform, afterVersion, history);
      trigger = beforeCommit && beforeVersion !== afterVersion ? 'version-bump' : 'manual';
    } else if (beforeCommit) {
      const versionChanged = beforeVersion !== afterVersion;
      const notesChanged = candidateNotesPath !== null && changedFiles.has(candidateNotesPath);
      if (versionChanged) {
        parseVersion(afterVersion);
        if (beforeVersion !== null && isValidVersion(beforeVersion) && compareVersions(afterVersion, beforeVersion) < 0) {
          throw new Error(`Refusing downgrade for ${currentPlatform}: ${beforeVersion} -> ${afterVersion}`);
        }
        assertVersionMonotonic(currentPlatform, afterVersion, history);
        trigger = 'version-bump';
      } else if (notesChanged) {
        if (pHistory.versions.has(afterVersion)) {
          decisions[currentPlatform] = skipped('already-released');
          continue;
        }
        assertVersionMonotonic(currentPlatform, afterVersion, history);
        trigger = 'notes-recovery';
      } else {
        decisions[currentPlatform] = skipped('unchanged');
        continue;
      }
    } else {
      parseVersion(afterVersion);
      if (pHistory.versions.has(afterVersion)) {
        decisions[currentPlatform] = skipped('already-released');
        continue;
      }
      assertVersionMonotonic(currentPlatform, afterVersion, history);
      trigger = 'manual';
    }

    const build = currentPlatform === 'android' ? history.android.nextBuild : undefined;
    const tag = formatReleaseTag(currentPlatform, afterVersion, build, config);
    if (history.existingTags.has(tag)) {
      throw new Error(`Release tag ${tag} already exists; refusing duplicate release`);
    }

    const rawNotes = readGitFileAtCommit(afterCommit, candidateNotesPath, cwd);
    if (rawNotes === null) {
      decisions[currentPlatform] = {
        ...baseInfo,
        shouldRelease: false,
        status: 'paused',
        trigger,
        reason: 'missing-notes',
        pauseReason: `Missing release notes: ${candidateNotesPath}`,
        ...(currentPlatform === 'android' ? { build } : {}),
        tag,
      };
      continue;
    }

    if (!normalizeReleaseNotes(rawNotes)) {
      decisions[currentPlatform] = {
        ...baseInfo,
        shouldRelease: false,
        status: 'paused',
        trigger,
        reason: 'empty-notes',
        pauseReason: `Release notes file is empty: ${candidateNotesPath}`,
        ...(currentPlatform === 'android' ? { build } : {}),
        tag,
      };
      continue;
    }

    decisions[currentPlatform] = {
      ...baseInfo,
      shouldRelease: true,
      status: 'ready',
      trigger,
      reason: null,
      pauseReason: null,
      ...(currentPlatform === 'android' ? { build } : {}),
      tag,
    };
  }

  return {
    repository: config.repository,
    commit: afterCommit,
    before: beforeCommit,
    platformFilter,
    windows: decisions.windows,
    android: decisions.android,
  };
}

export async function patchAndroidBuild(build, {
  cwd = process.cwd(),
  file,
  config = loadReleaseConfig(),
} = {}) {
  const parsedBuild = parseBuildArg(build);
  const filePath = resolve(cwd, file || getPlatformConfig('android', config).versionFile);
  const raw = await readFile(filePath, 'utf8');
  const parsed = JSON.parse(raw);
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new Error(`Invalid JSON object in ${filePath}`);
  }
  const previousBuild = parsed.build ?? null;
  const updated = { ...parsed, build: parsedBuild };
  await writeFile(filePath, `${JSON.stringify(updated, null, 2)}\n`, 'utf8');
  return {
    file: filePath,
    version: typeof parsed.version === 'string' ? parsed.version : null,
    previousBuild,
    build: parsedBuild,
  };
}

export function validateReleaseRecheck({
  platform,
  version,
  build,
  tags = [],
  releases = [],
  config = loadReleaseConfig(),
}) {
  const pCfg = getPlatformConfig(platform, config);
  parseVersion(version);

  const hasBuild = build !== undefined && build !== null && build !== '';
  let parsedBuild;
  if (platform === 'android') {
    if (!hasBuild) throw new Error('Missing --build for Android recheck');
    parsedBuild = parseBuildArg(build);
  } else if (hasBuild) {
    throw new Error('Windows recheck does not accept --build');
  }

  const history = analyzeFormalHistory({ tags, releases, config });
  const tag = formatReleaseTag(platform, version, parsedBuild, config);

  if (history.existingTags.has(tag)) {
    throw new Error(`Release tag ${tag} already exists; refusing duplicate or overwrite`);
  }
  assertVersionMonotonic(platform, version, history);

  if (platform === 'android') {
    const expectedBuild = history.android.nextBuild;
    if (parsedBuild !== expectedBuild) {
      throw new Error(
        `Stale Android build ${parsedBuild}: expected ${expectedBuild} (latest build is ${history.android.effectiveBaseBuild}); rebuild required`,
      );
    }
  }

  return {
    ok: true,
    platform,
    version,
    ...(platform === 'android' ? {
      build: parsedBuild,
      expectedBuild: history.android.nextBuild,
      latestPublishedBuild: history.android.effectiveBaseBuild,
    } : {}),
    latestPublishedVersion: history[platform].latest?.version ?? null,
    latestPublishedTag: history[platform].latest?.tag ?? null,
    tag,
    latestTag: pCfg.latestTag,
  };
}

export async function recheckRelease({
  platform,
  version,
  build,
  cwd = process.cwd(),
  config = loadReleaseConfig(),
  tags,
  releases,
  token = process.env.GITHUB_TOKEN,
  remote = 'origin',
  fetchImpl = globalThis.fetch,
}) {
  let resolvedTags = tags;
  let resolvedReleases = releases;
  if (resolvedTags === undefined || resolvedReleases === undefined) {
    const loaded = await loadRemoteState({ cwd, config, token, remote, preferRemote: true, fetchImpl });
    if (resolvedTags === undefined) resolvedTags = loaded.tags;
    if (resolvedReleases === undefined) resolvedReleases = loaded.releases;
  }
  return validateReleaseRecheck({
    platform,
    version,
    build,
    tags: resolvedTags,
    releases: resolvedReleases,
    config,
  });
}

export function parseFlagArgs(argv, allowedFlags) {
  const flags = {};
  const positionals = [];
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg.startsWith('--')) {
      const eq = arg.indexOf('=');
      const name = eq >= 0 ? arg.slice(2, eq) : arg.slice(2);
      if (!allowedFlags.includes(name)) {
        throw new Error(`Unknown option: --${name}`);
      }
      if (eq >= 0) {
        flags[name] = arg.slice(eq + 1);
      } else {
        if (i + 1 >= argv.length) throw new Error(`Missing value for --${name}`);
        flags[name] = argv[++i];
      }
    } else if (arg.startsWith('-')) {
      throw new Error(`Unknown option: ${arg}`);
    } else {
      positionals.push(arg);
    }
  }
  return { flags, positionals };
}

async function runCli(argv) {
  const [command, ...rest] = argv;
  if (command === 'detect') {
    const { flags, positionals } = parseFlagArgs(rest, ['before', 'after', 'platform']);
    if (positionals.length) throw new Error(`Unexpected argument: ${positionals[0]}`);
    const result = await detectReleases({
      before: flags.before,
      after: flags.after,
      platform: flags.platform,
    });
    console.log(JSON.stringify(result, null, 2));
    return;
  }

  if (command === 'patch-android-build') {
    const { flags, positionals } = parseFlagArgs(rest, ['file']);
    if (positionals.length !== 1) {
      throw new Error('Usage: node scripts/release/release.mjs patch-android-build <build>');
    }
    const result = await patchAndroidBuild(positionals[0], { file: flags.file });
    console.log(JSON.stringify(result, null, 2));
    return;
  }

  if (command === 'recheck') {
    const { flags, positionals } = parseFlagArgs(rest, ['platform', 'version', 'build']);
    if (positionals.length) throw new Error(`Unexpected argument: ${positionals[0]}`);
    if (!flags.platform || !flags.version) {
      throw new Error('Usage: node scripts/release/release.mjs recheck --platform <windows|android> --version <ver> [--build <num>]');
    }
    const result = await recheckRelease({
      platform: flags.platform,
      version: flags.version,
      build: flags.build,
    });
    console.log(JSON.stringify(result, null, 2));
    return;
  }

  throw new Error(
    'Usage: node scripts/release/release.mjs <detect|patch-android-build|recheck> ...',
  );
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  await runCli(process.argv.slice(2));
}
