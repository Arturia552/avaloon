use super::Release;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) fn verify_release(release: &Release, key: Option<&str>) -> Result<()> {
    let key = key.context("客户端未配置更新公钥")?;
    hex::decode_to_slice(&release.sha256, &mut [0; 32]).context("更新清单中的安装包摘要无效")?;
    workbench_protocol::verify_record_digest(
        key,
        "windows-update/v1",
        &[&release.version, &release.sha256, &release.notes],
        &release.signature,
    )
    .context("更新签名无效")
}

pub(super) fn verify_file(mut file: impl Read, expected: &str) -> Result<()> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    ensure!(hex::encode(hash.finalize()) == expected, "安装包摘要不匹配");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_node_release_and_rejects_tampering() -> Result<()> {
        let key = Some("e83e843efd912a3195ad3255b35fe5d7e57989da084d6c0fa3485335f03a838e");
        let mut release = Release {
            platform: "windows".into(),
            version: "1.2.3".into(),
            tag: "windows-v1.2.3".into(),
            notes: "更新说明\n第二行".into(),
            url: "https://github.com/Arturia552/avaloon/releases/download/windows-v1.2.3/Avalonz-setup.exe".into(),
            sha256: "2469cf890a7ee11c2ebdf8bb0ccef795d78638d9cf08d5b4b3483111f0c8f34d".into(),
            signature: concat!(
                "6b7774837f783980242f1fb0793a1f178920715accda444bf82c3f31d34a255c",
                "370b7843a0f645c8128f39b410b92539f79b0c0d64aadcd5889a1cc0fb7fa107"
            )
            .into(),
        };
        verify_release(&release, key)?;
        verify_file(&b"Avalonz installer fixture"[..], &release.sha256)?;
        assert!(verify_release(&release, None).is_err());
        assert!(verify_file(&b"changed"[..], &release.sha256).is_err());
        let digest = release.sha256.clone();
        release.sha256.push_str("\n更新说明");
        release.notes = "第二行".into();
        assert!(verify_release(&release, key).is_err());
        release.sha256 = digest;
        release.notes = "更新说明\n第二行".into();
        release.notes.push('!');
        assert!(verify_release(&release, key).is_err());
        release.notes.pop();
        release.version = "1.2.4".into();
        assert!(verify_release(&release, key).is_err());
        Ok(())
    }
}
