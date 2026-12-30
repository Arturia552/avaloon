use super::Release;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) fn verify_release(release: &Release, key: Option<&str>) -> Result<()> {
    let key = key.context("客户端未配置更新公钥")?;
    hex::decode_to_slice(&release.sha256, &mut [0; 32]).context("更新清单中的安装包摘要无效")?;
    avaloon_protocol::verify_record_digest(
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
        let key = Some("ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c");
        let mut release = Release {
            platform: "windows".into(),
            version: "1.2.3".into(),
            tag: "windows-v1.2.3".into(),
            notes: "更新说明\n第二行".into(),
            url: "https://github.com/Arturia552/avaloon/releases/download/windows-v1.2.3/Avaloon-setup.exe".into(),
            sha256: "fb420a9dcb795b05333f9ce6c35b93c6faf07036aacb12ad1bc4b27f8556b5a4".into(),
            signature: concat!(
                "30890549d83e333bddddaddad1007e8e1a529df1bfa265c53302f8b6d8798764",
                "76427a58ed7cd01bbfb7e2cc4724cd29ef2f323d5ea61fe22b7f9771d72ea505"
            )
            .into(),
        };
        verify_release(&release, key)?;
        verify_file(&b"Avaloon installer fixture"[..], &release.sha256)?;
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
