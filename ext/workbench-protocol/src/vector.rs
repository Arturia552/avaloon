//! Shared cross-platform `workbench/1` test vector and protocol unit tests.

/// Canonical pairing vector shared across desktop gateway and mobile client tests.
pub const PC: &str = "pc-1";
pub const DEVICE_ID: &str = "phone-1";
pub const MODE: &str = "pair";
pub const INVITE: &str = "11111111111111111111111111111111";
pub const CONN: &str = "22222222222222222222222222222222";
pub const HOST_SEED: &str = "0101010101010101010101010101010101010101010101010101010101010101";
pub const CLIENT_SEED: &str = "0202020202020202020202020202020202020202020202020202020202020202";
pub const HOST_X25519_PRIVATE: &str =
    "0303030303030303030303030303030303030303030303030303030303030303";
pub const CLIENT_X25519_PRIVATE: &str =
    "0404040404040404040404040404040404040404040404040404040404040404";
pub const SALT: &str = "0202020202020202020202020202020202020202020202020202020202020202";
pub const HOST_PK: &str = "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c";
pub const HOST_EPH: &str = "5dfedd3b6bd47f6fa28ee15d969d5bb0ea53774d488bdaf9df1c6e0124b3ef22";
pub const CLIENT_PK: &str = "8139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b394";
pub const CLIENT_EPH: &str = "ac01b2209e86354fb853237b5de0f4fab13c7fcbf433a61c019369617fecf10b";
pub const COMMIT: &str = "1d1c0798929be74253f0e1a977d888c7fdd5d7ff04ad98dfdefac2322354fd57";
pub const H: &str = "9bc3872df36e3d661971564c50aed00ae2d805715d3b8c92f8ca7c87c37a47f6";
pub const T: &str = "6c4ebf1fdbf407790f67f92973cbad37163659387c2ba9631199225263f206eb";
pub const HOST_SIG: &str = "1323e8d88f54704f58a436039b7b2ca2244f68a3055af862742ce9bed0db77a393950ab51e253673a3ccda41be76e713c7cf666fe5e47e747b57ee9ee89ebe05";
pub const CLIENT_SIG: &str = "9d0ee741e23a8f5e9aa6df1aad4be8365b022cf6cb6a63056a4d0b2660a97012c90a11111ffa07c5ac9073e2f3b65d322707342b5e285fdebcfb724a8c8a4e0b";
pub const Z: &str = "40e47a3f525bdcac491d418978d7db5af623ac7afe7623c6d78a5d4fce9d0f63";
pub const C2H: &str = "1a518107e5662a2ee0a4df477088cb7a1e1f32f128f055a4c80fda9cb070770f";
pub const H2C: &str = "272d951f9c4d35529555a87b8b8a1f791c3625fb1613c95e94c1d8b7de483262";
pub const SAS: &str = "28a7a7f3";
pub const CODE: &str = "076147";
pub const FRAME: &str = "AAAAAAAAAAArgHMXu66lPRbczsWWxwE0UTGQLNs4gS5wYtD6nlZMYMRpQxfRcvw=";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AuthMode, AuthOutcome, AuthPhase, AuthorizationState, BINARY_ABORT_TAG, BINARY_CHUNK_TAG,
        BINARY_FLAG_DEFLATE, BINARY_JSON_TAG, BINARY_RPC_REQ_TAG, BINARY_RPC_TAG, BinaryPayload,
        CHUNK_BYTES, ChunkReceiver, ClientHandshake, DEFLATE_THRESHOLD, FRAME_BYTES, HostOpening,
        OutboundStream, RecordCipher, STREAM_BYTES, SigningKey, StaticSecret, TEXT_DEFLATE_PREFIX,
        TEXT_JSON_PREFIX, TransportCaps, base64_decode_canonical, base64_encode,
        compress_raw_deflate, decode_binary_payload, decode_lower_hex, decode_text_json,
        decode_text_json_frame, decompress_raw_deflate, encode_binary_json,
        encode_binary_rpc_request, encode_binary_rpc_response, encode_text_json,
        encrypt_host_binary_json_frames, encrypt_host_binary_rpc_frames, record_digest,
        seal_client_binary_frames,
    };
    use anyhow::Result;
    use flate2::{Compression, write::DeflateEncoder};
    use serde_json::{Value, json};
    use std::io::Write;
    use std::time::Instant;

    fn start_client(pinned: Option<&str>) -> ClientHandshake {
        ClientHandshake::start_with_entropy(
            DEVICE_ID,
            CLIENT_SEED,
            PC,
            CONN,
            INVITE,
            pinned,
            [4u8; 32],
            SALT,
        )
        .expect("valid vector handshake")
    }

    fn established_pair() -> Result<(crate::HostChannel, crate::ClientEstablished)> {
        let host_key = SigningKey::from_bytes(&decode_lower_hex::<32>(HOST_SEED)?);
        let client = start_client(None);
        let (opening, ack) = HostOpening::start(
            &host_key,
            PC,
            CONN,
            client.hello(),
            StaticSecret::from(decode_lower_hex::<32>(HOST_X25519_PRIVATE)?),
        )?;
        let est = client.accept_ack(&ack)?;
        let host = opening.open(est.open())?;
        Ok((host, est))
    }

    fn pseudo_random_bytes(len: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.push((state & 0xff) as u8);
        }
        out
    }

    fn raw_deflate_bytes(data: &[u8]) -> Vec<u8> {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn host_and_client_reproduce_pairing_vector_and_reject_tampering() -> Result<()> {
        let client = start_client(None);
        assert_eq!(client.hello()["commit"], COMMIT);

        let host_key = SigningKey::from_bytes(&decode_lower_hex::<32>(HOST_SEED)?);
        let (opening, ack) = HostOpening::start(
            &host_key,
            PC,
            CONN,
            client.hello(),
            StaticSecret::from(decode_lower_hex::<32>(HOST_X25519_PRIVATE)?),
        )?;
        assert_eq!(ack["host_pk"], HOST_PK);
        assert_eq!(ack["host_eph"], HOST_EPH);
        assert_eq!(ack["sig"], HOST_SIG);

        let mut established = client.accept_ack(&ack)?;
        assert_eq!(established.open()["client_pk"], CLIENT_PK);
        assert_eq!(established.open()["client_eph"], CLIENT_EPH);
        assert_eq!(hex::encode(established.transcript()), T);
        assert_eq!(established.client_sig(), CLIENT_SIG);
        assert_eq!(established.code(), CODE);
        assert_eq!(established.host_pk(), HOST_PK);

        let mut host_ch = opening.open(established.open())?;
        assert_eq!(hex::encode(host_ch.transcript()), T);
        assert_eq!(host_ch.code(), CODE);

        let frame = host_ch.encrypt_frame(CONN, br#"{"kind":"pair_pending"}"#)?;
        assert_eq!(frame["data"], FRAME);
        let decrypted = established
            .channel_mut()
            .open_json(frame["data"].as_str().unwrap())?;
        assert_eq!(decrypted, json!({"kind": "pair_pending"}));

        assert!(
            established
                .channel_mut()
                .open_json(frame["data"].as_str().unwrap())
                .is_err()
        );

        let proof = json!({
            "kind": "client_proof",
            "sig": established.client_sig(),
            "device_name": "phone",
        });
        let sealed_proof = established.channel_mut().seal_json(&proof)?;
        let opened_proof: Value = serde_json::from_slice(&host_ch.decrypt(&sealed_proof)?)?;
        assert_eq!(host_ch.proof(&opened_proof)?, "phone");
        assert!(host_ch.decrypt(&sealed_proof).is_err());

        let mut fresh_cipher =
            RecordCipher::new(decode_lower_hex::<32>(H2C)?, decode_lower_hex::<32>(T)?);
        assert_eq!(
            fresh_cipher.seal_bytes(br#"{"kind":"pair_pending"}"#)?,
            FRAME
        );
        let seq1_frame = fresh_cipher.seal_bytes(br#"{"kind":"auth_ok"}"#)?;
        let mut receiver = start_client(None).accept_ack(&ack)?;
        assert!(receiver.channel_mut().open_json(&seq1_frame).is_err());
        let mut damaged = base64_decode_canonical(FRAME)?;
        *damaged.last_mut().unwrap() ^= 1;
        assert!(
            receiver
                .channel_mut()
                .open_json(&base64_encode(&damaged))
                .is_err()
        );
        let non_canonical = format!("{FRAME} ");
        assert!(receiver.channel_mut().open_json(&non_canonical).is_err());

        let pin_err = start_client(Some(CLIENT_PK)).accept_ack(&ack).unwrap_err();
        assert!(pin_err.to_string().contains("公钥"), "{pin_err}");

        let mut bad_ack = ack.clone();
        bad_ack["host_eph"] = json!(CLIENT_EPH);
        let sig_err = start_client(None).accept_ack(&bad_ack).unwrap_err();
        assert!(sig_err.to_string().contains("签名"), "{sig_err}");

        let zero = "00".repeat(32);
        let mut low_order_open = established.open().clone();
        low_order_open["client_eph"] = json!(zero);
        let low_commit = hex::encode(record_digest(
            "commit",
            &[DEVICE_ID, CLIENT_PK, &zero, SALT],
        ));
        let low_hello = json!({
            "kind": "hello",
            "v": 1,
            "mode": "pair",
            "invite": INVITE,
            "commit": low_commit,
        });
        let (low_opening, _) = HostOpening::start(
            &host_key,
            PC,
            CONN,
            &low_hello,
            StaticSecret::from([3u8; 32]),
        )?;
        assert!(low_opening.open(&low_order_open).is_err());

        assert!(
            ClientHandshake::start_with_entropy(
                DEVICE_ID,
                CLIENT_SEED,
                PC,
                CONN,
                "",
                None,
                [4u8; 32],
                SALT,
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn authorization_state_enforces_phase_transitions_and_messages() -> Result<()> {
        for kind in ["pair_ok", "auth_ok", "chunk", "event"] {
            let mut st = AuthorizationState::new(AuthMode::Pair);
            let err = st
                .accept(&json!({"kind": kind, "pc_name": "PC"}))
                .unwrap_err();
            assert_eq!(err.to_string(), "授权消息与当前连接状态不符");
            assert_eq!(st.phase(), AuthPhase::Ended);
        }

        let mut rejected = AuthorizationState::new(AuthMode::Pair);
        assert_eq!(
            rejected.accept(&json!({"kind": "pair_pending"}))?,
            AuthOutcome::Pending
        );
        assert_eq!(rejected.phase(), AuthPhase::Pending);
        let err = rejected
            .accept(&json!({"kind": "pair_end", "reason": "rejected"}))
            .unwrap_err();
        assert_eq!(err.to_string(), "PC 已拒绝配对");
        assert!(
            rejected
                .accept(&json!({"kind": "pair_ok", "pc_name": "PC"}))
                .is_err()
        );

        let mut expired = AuthorizationState::new(AuthMode::Pair);
        let err = expired
            .accept(&json!({"kind": "pair_end", "reason": "expired"}))
            .unwrap_err();
        assert_eq!(err.to_string(), "配对邀请已过期");

        let mut auth = AuthorizationState::new(AuthMode::Auth);
        assert!(auth.accept(&json!({"kind": "pair_pending"})).is_err());
        let mut auth = AuthorizationState::new(AuthMode::Auth);
        assert_eq!(
            auth.accept(&json!({"kind": "auth_ok"}))?,
            AuthOutcome::Online {
                pc_name: None,
                caps: TransportCaps::none(),
            }
        );
        assert_eq!(auth.phase(), AuthPhase::Online);

        let mut pair = AuthorizationState::new(AuthMode::Pair);
        pair.accept(&json!({"kind": "pair_pending"}))?;
        assert_eq!(
            pair.accept(&json!({"kind": "pair_ok", "pc_name": "Studio"}))?,
            AuthOutcome::Online {
                pc_name: Some("Studio".into()),
                caps: TransportCaps::none(),
            }
        );
        assert!(
            pair.accept(&json!({"kind": "pair_ok", "pc_name": "Studio"}))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn deflate_ratio_skip_incompressible_and_block_compression_bomb() -> Result<()> {
        assert!(compress_raw_deflate(&vec![b'a'; DEFLATE_THRESHOLD - 1])?.is_none());

        let repetitive = json!({
            "id": "sync-1",
            "result": {
                "items": vec!["status:running;branch:main;workspace:avalonz"; 80],
            }
        });
        let raw_json = serde_json::to_vec(&repetitive)?;
        let compressed = compress_raw_deflate(&raw_json)?.expect("compressible payload");
        assert!(
            compressed.len() * 5 < raw_json.len(),
            "expected >5x compression, got {} vs {}",
            compressed.len(),
            raw_json.len()
        );
        assert_eq!(decompress_raw_deflate(&compressed)?, raw_json);

        let random_raw = pseudo_random_bytes(2048);
        assert!(compress_raw_deflate(&random_raw)?.is_none());

        let tiny_msg = json!({"id": "tiny", "ok": true});
        let tiny_bin = encode_binary_json(&tiny_msg, TransportCaps::all())?;
        assert_eq!(tiny_bin[0], BINARY_JSON_TAG);
        assert_eq!(tiny_bin[1], 0);
        assert_eq!(
            encode_text_json(&tiny_msg, TransportCaps::all())?[0],
            TEXT_JSON_PREFIX
        );

        let mut high_entropy = String::new();
        for b in 0x21u32..=0x7e {
            if b != u32::from(b'"') && b != u32::from(b'\\') {
                high_entropy.push(char::from_u32(b).unwrap());
            }
        }
        for i in 0u32..64 {
            let lead = 0x80 + (i % 30) * 64;
            let trail = (i * 19 + 7) % 64;
            high_entropy.push(char::from_u32(lead + trail).unwrap());
        }
        for i in 0u32..16 {
            let cp = 0x1000 + i * 0x1000 + ((i * 23 + 11) % 64) * 64 + ((i * 31 + 5) % 64);
            if let Some(ch) = char::from_u32(cp) {
                high_entropy.push(ch);
            }
        }
        let incompressible_msg = json!({"id": "rand-1", "data": high_entropy});
        assert!(serde_json::to_vec(&incompressible_msg)?.len() >= DEFLATE_THRESHOLD);
        let bin_plain = encode_binary_json(&incompressible_msg, TransportCaps::all())?;
        assert_eq!(bin_plain[0], BINARY_JSON_TAG);
        assert_eq!(bin_plain[1], 0);
        let text_plain = encode_text_json(&incompressible_msg, TransportCaps::all())?;
        assert_eq!(text_plain[0], TEXT_JSON_PREFIX);

        let max_valid = raw_deflate_bytes(&vec![b'x'; STREAM_BYTES]);
        assert_eq!(decompress_raw_deflate(&max_valid)?.len(), STREAM_BYTES);

        let bomb = raw_deflate_bytes(&vec![b'z'; STREAM_BYTES + 1]);
        assert!(bomb.len() < CHUNK_BYTES, "bomb fits in a single frame");
        assert!(decompress_raw_deflate(&bomb).is_err());

        let mut bin_bomb = Vec::with_capacity(2 + bomb.len());
        bin_bomb.push(BINARY_JSON_TAG);
        bin_bomb.push(BINARY_FLAG_DEFLATE);
        bin_bomb.extend_from_slice(&bomb);
        assert!(decode_binary_payload(&bin_bomb, TransportCaps::all()).is_err());

        let mut text_bomb = Vec::with_capacity(1 + bomb.len());
        text_bomb.push(TEXT_DEFLATE_PREFIX);
        text_bomb.extend_from_slice(&bomb);
        assert!(decode_text_json_frame(&text_bomb, TransportCaps::all()).is_err());
        assert!(decode_text_json(&text_bomb, TransportCaps::all()).is_err());
        Ok(())
    }

    #[test]
    fn binary_frames_single_and_chunked_round_trip_both_directions() -> Result<()> {
        let (mut host, mut est) = established_pair()?;
        let now = Instant::now();
        let caps = TransportCaps::all();
        let mut host_rx = ChunkReceiver::new();
        let mut client_rx = ChunkReceiver::new();

        let req_json = json!({
            "id": "j1",
            "route": "/coordinator",
            "body": { "text": "hello world ".repeat(64) },
        });
        let c2h_json = est.channel_mut().seal_binary_json(CONN, &req_json, caps)?;
        let host_plain = host.open_binary_frame(CONN, &c2h_json)?;
        assert_eq!(host_plain[0], BINARY_JSON_TAG);
        assert_eq!(host_plain[1], BINARY_FLAG_DEFLATE);
        assert!(
            decode_binary_payload(
                &host_plain,
                TransportCaps {
                    binary: true,
                    deflate: false,
                    notice: false,
                }
            )
            .is_err()
        );
        assert_eq!(
            host_rx.receive_binary(&host_plain, caps, now)?,
            Some(BinaryPayload::Json(req_json))
        );

        let reply_json = json!({"id": "j1", "result": {"ok": true, "note": "x".repeat(400)}});
        let h2c_json = host.encrypt_binary_json(CONN, &reply_json, caps)?;
        assert_eq!(
            est.channel_mut()
                .open_binary_payload(CONN, &h2c_json, caps)?,
            BinaryPayload::Json(reply_json)
        );

        let req_meta = json!({"route": "/attachments/upload", "name": "a.bin"});
        let req_bytes = b"\x00\x01\x02raw-binary-upload".to_vec();
        let c2h_req = est
            .channel_mut()
            .seal_binary_rpc_req(CONN, "up-1", &req_meta, &req_bytes)?;
        assert_eq!(
            host.open_binary_payload(CONN, &c2h_req, caps)?,
            BinaryPayload::RpcRequest {
                id: "up-1".into(),
                meta: req_meta.clone(),
                payload: req_bytes,
            }
        );

        assert_eq!(
            encode_binary_rpc_response("dl-1", b"binary-result")?[0],
            BINARY_RPC_TAG
        );
        let h2c_rpc = host.encrypt_binary_rpc(CONN, "dl-1", b"binary-result")?;
        assert_eq!(
            est.channel_mut().open_binary_rpc(CONN, &h2c_rpc)?,
            ("dl-1".into(), b"binary-result".to_vec())
        );

        let big_upload = pseudo_random_bytes(CHUNK_BYTES + 12_345);
        let req_plain = encode_binary_rpc_request("up-big", &req_meta, &big_upload)?;
        assert_eq!(req_plain[0], BINARY_RPC_REQ_TAG);
        let req_frames = seal_client_binary_frames(est.channel_mut(), CONN, &req_plain)?;
        assert_eq!(req_frames.len(), 2);
        let mut host_got = None;
        for frame in req_frames {
            assert!(frame.len() <= FRAME_BYTES);
            let plain = host.open_binary_frame(CONN, &frame)?;
            assert_eq!(plain[0], BINARY_CHUNK_TAG);
            host_got = host_rx.receive_binary(&plain, caps, now)?;
        }
        assert_eq!(
            host_got,
            Some(BinaryPayload::RpcRequest {
                id: "up-big".into(),
                meta: req_meta,
                payload: big_upload,
            })
        );

        let big_download = pseudo_random_bytes(CHUNK_BYTES * 2 + 7);
        let rpc_frames = encrypt_host_binary_rpc_frames(&mut host, CONN, "dl-big", &big_download)?;
        assert_eq!(rpc_frames.len(), 3);
        let mut client_got = None;
        for frame in rpc_frames {
            assert!(frame.len() <= FRAME_BYTES);
            let plain = est.channel_mut().open_binary_frame(CONN, &frame)?;
            assert_eq!(plain[0], BINARY_CHUNK_TAG);
            client_got = client_rx.receive_binary(&plain, caps, now)?;
        }
        assert_eq!(
            client_got,
            Some(BinaryPayload::RpcResponse {
                id: "dl-big".into(),
                payload: big_download,
            })
        );

        let big_json = json!({
            "id": "j-big",
            "result": { "raw": base64_encode(&pseudo_random_bytes(CHUNK_BYTES + 500)) }
        });
        let json_frames = encrypt_host_binary_json_frames(&mut host, CONN, &big_json, caps)?;
        assert!(json_frames.len() >= 2);
        let mut client_json_got = None;
        for frame in json_frames {
            let plain = est.channel_mut().open_binary_frame(CONN, &frame)?;
            client_json_got = client_rx.receive_binary(&plain, caps, now)?;
        }
        assert_eq!(client_json_got, Some(BinaryPayload::Json(big_json)));

        let mut nested_inner = vec![BINARY_CHUNK_TAG; CHUNK_BYTES + 10];
        nested_inner[0] = BINARY_CHUNK_TAG;
        let mut nested_stream = OutboundStream::new(CONN.into(), nested_inner)?;
        let c0 = nested_stream.next_binary_chunk().unwrap();
        let c1 = nested_stream.next_binary_chunk().unwrap();
        assert!(client_rx.receive_binary(&c0, caps, now)?.is_none());
        assert!(client_rx.receive_binary(&c1, caps, now).is_err());

        let oversized = vec![0u8; FRAME_BYTES];
        assert!(host.encrypt_binary_frame(CONN, &oversized).is_err());
        let follow_up = host.encrypt_binary_json(CONN, &json!({"kind": "ping"}), caps)?;
        assert_eq!(
            est.channel_mut()
                .open_binary_payload(CONN, &follow_up, caps)?,
            BinaryPayload::Json(json!({"kind": "ping"}))
        );

        let payload = encode_binary_rpc_request(
            "cancel-1",
            &json!({"route": "/attachments/upload"}),
            &pseudo_random_bytes(CHUNK_BYTES * 2 + 100),
        )?;
        let mut c_stream = OutboundStream::new(CONN.into(), payload)?;
        let c_chunk0 = c_stream
            .next_binary_frame(est.channel_mut(), CONN)?
            .expect("chunk 0");
        let h_plain0 = host.open_binary_frame(CONN, &c_chunk0)?;
        assert!(host_rx.receive_binary(&h_plain0, caps, now)?.is_none());
        let c_abort = est
            .channel_mut()
            .seal_binary_abort(CONN, c_stream.stream())?;
        let h_abort_plain = host.open_binary_frame(CONN, &c_abort)?;
        assert_eq!(h_abort_plain[0], BINARY_ABORT_TAG);
        assert!(host_rx.receive_binary(&h_abort_plain, caps, now)?.is_none());
        let next_req = json!({"id": "after-abort", "route": "/ping"});
        let c_next = est.channel_mut().seal_binary_json(CONN, &next_req, caps)?;
        let h_next_plain = host.open_binary_frame(CONN, &c_next)?;
        assert_eq!(
            host_rx.receive_binary(&h_next_plain, caps, now)?,
            Some(BinaryPayload::Json(next_req))
        );
        let stale_chunk1 = c_stream.next_binary_chunk().expect("chunk 1");
        assert!(host_rx.receive_binary(&stale_chunk1, caps, now).is_err());

        let h_payload =
            encode_binary_rpc_response("dl-cancel", &pseudo_random_bytes(CHUNK_BYTES + 10))?;
        let mut h_stream = OutboundStream::new(CONN.into(), h_payload)?;
        let h_chunk0 = h_stream
            .next_host_binary_frame(&mut host, CONN)?
            .expect("host chunk 0");
        let c_plain0 = est.channel_mut().open_binary_frame(CONN, &h_chunk0)?;
        assert!(client_rx.receive_binary(&c_plain0, caps, now)?.is_none());
        let h_abort = host.encrypt_binary_abort(CONN, h_stream.stream())?;
        let c_abort_plain = est.channel_mut().open_binary_frame(CONN, &h_abort)?;
        assert!(
            client_rx
                .receive_binary(&c_abort_plain, caps, now)?
                .is_none()
        );
        let h_next = host.encrypt_binary_json(CONN, &json!({"id": "ok", "result": 1}), caps)?;
        assert_eq!(
            est.channel_mut().open_binary_payload(CONN, &h_next, caps)?,
            BinaryPayload::Json(json!({"id": "ok", "result": 1}))
        );
        Ok(())
    }
}
