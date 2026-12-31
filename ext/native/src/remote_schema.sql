CREATE TABLE remote_config(
  id INTEGER PRIMARY KEY CHECK(id=1), enabled INTEGER NOT NULL DEFAULT 0,
  pc_id TEXT NOT NULL, pc_name TEXT NOT NULL, secret_key TEXT NOT NULL, public_key TEXT NOT NULL,
  relay_url TEXT NOT NULL DEFAULT '',
  prevent_sleep INTEGER NOT NULL DEFAULT 0,
  tunnel_domain TEXT NOT NULL DEFAULT '', tunnel_token TEXT NOT NULL DEFAULT '',
  tunnel_port INTEGER NOT NULL DEFAULT 8787, cloudflared_path TEXT NOT NULL DEFAULT '',
  direct_port INTEGER NOT NULL DEFAULT 41821, allow_cgnat_direct INTEGER NOT NULL DEFAULT 1
) STRICT;
CREATE TABLE remote_devices(
  id TEXT PRIMARY KEY, name TEXT NOT NULL, public_key TEXT NOT NULL UNIQUE,
  created_at INTEGER NOT NULL, last_seen_at INTEGER NOT NULL,
  kind TEXT NOT NULL DEFAULT 'mobile' CHECK(kind IN ('mobile','owner_pc')),
  client_ticket TEXT NOT NULL DEFAULT ''
) STRICT;
CREATE TABLE listed_projects(root TEXT PRIMARY KEY REFERENCES projects(root) ON DELETE CASCADE) STRICT;
CREATE TABLE project_list_import(id INTEGER PRIMARY KEY CHECK(id=1)) STRICT;
CREATE TABLE uploads(
  handle TEXT PRIMARY KEY, device TEXT NOT NULL REFERENCES remote_devices(id) ON DELETE CASCADE,
  name TEXT NOT NULL, mime TEXT NOT NULL, bytes INTEGER NOT NULL, created_at INTEGER NOT NULL
) STRICT;
CREATE TABLE message_files(
  id TEXT PRIMARY KEY, message INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  name TEXT NOT NULL, mime TEXT NOT NULL, content TEXT NOT NULL
) STRICT;
CREATE INDEX message_files_message ON message_files(message);
CREATE TABLE remote_peers(
  pc_id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  host_public_key TEXT NOT NULL UNIQUE,
  relay_url TEXT NOT NULL DEFAULT '',
  client_ticket TEXT NOT NULL DEFAULT '',
  direct_endpoints TEXT NOT NULL DEFAULT '[]',
  role TEXT NOT NULL DEFAULT 'owner' CHECK(role IN ('owner')),
  created_at INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL
) STRICT;
CREATE TABLE repo_identities(
  root TEXT PRIMARY KEY REFERENCES projects(root) ON DELETE CASCADE,
  fingerprint TEXT NOT NULL,
  origin_url TEXT NOT NULL DEFAULT '',
  root_commit TEXT NOT NULL DEFAULT ''
) STRICT;
CREATE INDEX repo_identities_fingerprint ON repo_identities(fingerprint);
CREATE TABLE peer_repo_overrides(
  peer_pc_id TEXT NOT NULL REFERENCES remote_peers(pc_id) ON DELETE CASCADE,
  local_root TEXT NOT NULL REFERENCES projects(root) ON DELETE CASCADE,
  remote_root TEXT NOT NULL,
  PRIMARY KEY(peer_pc_id, local_root)
) STRICT;
CREATE TABLE remote_peer_cache(
  peer_pc_id TEXT NOT NULL REFERENCES remote_peers(pc_id) ON DELETE CASCADE,
  cache_key TEXT NOT NULL,
  payload BLOB NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY(peer_pc_id, cache_key)
) STRICT;
CREATE TABLE pending_outbound_intros(
  target_pc_id TEXT NOT NULL,
  intro_peer_pc TEXT NOT NULL,
  issued_at INTEGER NOT NULL,
  PRIMARY KEY(target_pc_id, intro_peer_pc)
) STRICT;
CREATE TABLE pending_peer_intros(
  peer_pc TEXT PRIMARY KEY,
  introducer_pc TEXT NOT NULL,
  payload TEXT NOT NULL,
  issued_at INTEGER NOT NULL
) STRICT;
CREATE TABLE handoff_transfers(
  transfer_id TEXT PRIMARY KEY,
  direction TEXT NOT NULL CHECK(direction IN ('outbound','inbound')),
  requirement TEXT NOT NULL,
  root TEXT NOT NULL,
  peer_pc_id TEXT NOT NULL,
  prev_state TEXT,
  status TEXT NOT NULL CHECK(status IN ('prepared','committed','rolled_back')),
  receipt TEXT,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX handoff_transfers_req ON handoff_transfers(requirement, direction);
CREATE INDEX handoff_transfers_pending ON handoff_transfers(direction, status, peer_pc_id);
