#[cfg(windows)]
use super::get;
use super::{Asset, DOWNLOADS, Release};
use reqwest::Url;
use semver::Version;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

pub(super) const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;
pub(super) const MAX_EXE: u64 = 128 * 1024 * 1024;
const MAX_MANIFEST: u64 = 128 * 1024;
const MANIFEST: &str = "SHA256SUMS.txt";

type Hash = [u8; 32];

#[derive(Debug)]
struct PublishedAsset {
    name: String,
    size: u64,
    url: Url,
    hash: Hash,
}

impl PublishedAsset {
    fn ensure(&self, len: u64, hash: Hash) -> Result<(), String> {
        if self.size == len && self.hash == hash {
            Ok(())
        } else {
            Err(format!(
                "GitHub size or SHA-256 did not match {}",
                self.name
            ))
        }
    }
}

#[derive(Debug)]
pub(super) struct Candidate {
    pub tag: String,
    pub version: Version,
    name: String,
    manifest: PublishedAsset,
    archive: PublishedAsset,
}

pub(super) fn parse_hash(s: &str) -> Result<Hash, String> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid SHA-256 checksum".into());
    }
    let mut hash = [0; 32];
    hex::decode_to_slice(s, &mut hash).map_err(|_| "invalid SHA-256 checksum")?;
    Ok(hash)
}

fn published(
    assets: &[Asset],
    tag: &str,
    name: &str,
    limit: u64,
) -> Result<PublishedAsset, String> {
    let mut matches = assets.iter().filter(|a| a.name == name);
    let asset = matches
        .next()
        .ok_or_else(|| format!("official asset {name} is missing"))?;
    if matches.next().is_some()
        || asset.state != "uploaded"
        || asset.size == 0
        || asset.size > limit
    {
        return Err(format!("invalid or duplicate official asset {name}"));
    }
    let wanted = format!("{DOWNLOADS}/download/{tag}/{name}");
    if asset.browser_download_url != wanted {
        return Err(format!("unexpected download URL for {name}"));
    }
    let hash = parse_hash(
        asset
            .digest
            .as_deref()
            .and_then(|s| s.strip_prefix("sha256:"))
            .ok_or_else(|| format!("GitHub did not provide a SHA-256 for {name}"))?,
    )?;
    Ok(PublishedAsset {
        name: name.into(),
        size: asset.size,
        url: Url::parse(&wanted).expect("validated release URL"),
        hash,
    })
}

impl Candidate {
    pub fn from_release(release: Release, current: Version) -> Result<Self, String> {
        let version = release.version()?;
        if version <= current {
            return Err("the release is not newer than the running Sage".into());
        }
        let name = format!("sage-{version}-x86_64-windows");
        let archive = published(
            &release.assets,
            &release.tag_name,
            &format!("{name}.zip"),
            MAX_ARCHIVE,
        )?;
        let manifest = published(&release.assets, &release.tag_name, MANIFEST, MAX_MANIFEST)?;
        Ok(Self {
            tag: release.tag_name,
            version,
            name,
            archive,
            manifest,
        })
    }

    #[cfg(windows)]
    pub async fn download(&self, image: &Path) -> Result<Hash, String> {
        let mut bytes = Vec::new();
        let size = get(
            self.manifest.url.clone(),
            self.manifest.size,
            &mut bytes,
            true,
        )
        .await?;
        self.manifest.ensure(size, Sha256::digest(&bytes).into())?;
        let wanted = checksum(&bytes, &self.archive.name)?;
        if wanted != self.archive.hash {
            return Err("the published manifest and GitHub asset digest disagree".into());
        }
        // The archive never goes into the install until its hash is known; only the one
        // expected member is read. No archive member can choose a local destination.
        let mut file = tempfile::tempfile_in(image.parent().ok_or("missing staging directory")?)
            .map_err(|e| e.to_string())?;
        let size = get(self.archive.url.clone(), self.archive.size, &mut file, true).await?;
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        self.archive
            .ensure(size, hash_reader(&mut file).map_err(|e| e.to_string())?)?;
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        extract(file, &format!("{}/sage.exe", self.name), image)?;
        windows_pe(image)?;
        hash_file(image)
    }
}

#[cfg(windows)]
pub(super) fn hash_bytes(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}

pub(super) fn hash_file(path: &Path) -> Result<Hash, String> {
    File::open(path)
        .and_then(|mut file| hash_reader(&mut file))
        .map_err(|e| e.to_string())
}

pub(super) fn hash_reader(input: &mut impl Read) -> io::Result<Hash> {
    let mut sha = Sha256::new();
    io::copy(&mut input.take(MAX_EXE + 1), &mut sha).and_then(|n| {
        if n <= MAX_EXE {
            Ok(sha.finalize().into())
        } else {
            Err(io::Error::other("executable exceeds the size limit"))
        }
    })
}

fn checksum(bytes: &[u8], name: &str) -> Result<Hash, String> {
    let manifest = std::str::from_utf8(bytes).map_err(|_| "checksum manifest is not UTF-8")?;
    let mut found = None;
    for line in manifest.lines() {
        let Some((hash, filename)) = line.split_once("  ") else {
            continue;
        };
        if filename == name {
            if found.is_some() {
                return Err("checksum listed more than once for the CLI archive".into());
            }
            found = Some(parse_hash(hash)?);
        }
    }
    found.ok_or_else(|| "checksum missing for the CLI archive".into())
}

fn extract(archive: impl Read + Seek, member: &str, image: &Path) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(archive).map_err(|e| format!("invalid release ZIP: {e}"))?;
    if zip.len() > 16 {
        return Err("too many files in the release ZIP".into());
    }
    let names = zip
        .file_names()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "invalid file name in the release ZIP")?;
    if names.iter().filter(|name| name.as_ref() == member).count() != 1 {
        return Err("release ZIP missing its expected Windows CLI".into());
    }
    let file = zip
        .by_name(member)
        .map_err(|_| "release ZIP missing its expected Windows CLI")?;
    let size = file.size();
    if !file.is_file() || file.is_symlink() || size == 0 || size > MAX_EXE {
        return Err("unexpected file type or size for the Windows CLI".into());
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(image)
        .map_err(|e| e.to_string())?;
    let written = io::copy(&mut file.take(MAX_EXE + 1), &mut output).map_err(|e| e.to_string())?;
    if written != size {
        return Err("unexpected extracted CLI size".into());
    }
    output.sync_all().map_err(|e| e.to_string())
}

pub(super) fn windows_pe(path: &Path) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut header = [0; 64];
    f.read_exact(&mut header)
        .map_err(|_| "missing Windows executable header")?;
    let offset = u32::from_le_bytes(header[60..64].try_into().unwrap());
    if !header.starts_with(b"MZ") || !(64..=1024 * 1024).contains(&offset) {
        return Err("not a Windows executable".into());
    }
    f.seek(SeekFrom::Start(offset.into()))
        .map_err(|e| e.to_string())?;
    let mut machine = [0; 6];
    f.read_exact(&mut machine)
        .map_err(|_| "missing Windows PE signature")?;
    if &machine != b"PE\0\0\x64\x86" {
        return Err("the release is not an x86_64 Windows executable".into());
    }
    Ok(())
}

pub(super) fn replace_verified(
    target: &Path,
    old: &Path,
    image: &Path,
    old_hash: Hash,
    new_hash: Hash,
) -> Result<(), String> {
    for path in [target, old, image] {
        let metadata = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !metadata.file_type().is_file() {
            return Err("the update needs regular executable files".into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return Err("Windows links and reparse points are not update targets".into());
            }
        }
    }
    windows_pe(image)?;
    if hash_file(image)? != new_hash
        || hash_file(old)? != old_hash
        || hash_file(target)? != old_hash
    {
        return Err("the staged binary, rollback copy, or current binary changed".into());
    }
    // The stage lives next to the executable on the same filesystem. This is a
    // rename over the old file, never truncate-then-write, and fails if it is locked.
    std::fs::rename(image, target).map_err(|e| format!("could not replace Sage: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    const TAG: &str = "v0.4.10";
    const ARCHIVE: &str = "sage-0.4.10-x86_64-windows.zip";
    const MEMBER: &str = "sage-0.4.10-x86_64-windows/sage.exe";
    const HEX: &str = "6314a8f4e445b95ba78c0179bef0e67dbc723953d6ff54fb29752dd02f8c064b";

    fn metadata() -> Release {
        let asset = |name| {
            serde_json::json!({
                "name": name, "size": 6, "state": "uploaded", "digest": format!("sha256:{HEX}"),
                "browser_download_url": format!("{DOWNLOADS}/download/{TAG}/{name}"),
            })
        };
        serde_json::from_value(serde_json::json!({
            "tag_name": TAG, "draft": false, "prerelease": false, "immutable": true,
            "author": {"login": "github-actions[bot]"},
            "assets": [asset(ARCHIVE), asset(MANIFEST)]
        }))
        .unwrap()
    }

    fn this() -> Version {
        Version::parse("0.4.9").unwrap()
    }

    fn pe(machine: u16) -> Vec<u8> {
        let mut bytes = vec![0; 64];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 64;
        bytes.extend_from_slice(b"PE\0\0");
        bytes.extend_from_slice(&machine.to_le_bytes());
        bytes
    }

    #[test]
    fn stable_official_metadata_and_exact_platform_asset_are_required() {
        let candidate = Candidate::from_release(metadata(), this()).unwrap();
        assert_eq!(candidate.tag, TAG);
        assert_eq!(candidate.version, Version::parse("0.4.10").unwrap());
        assert_eq!(candidate.name, "sage-0.4.10-x86_64-windows");
        assert_eq!(candidate.archive.name, ARCHIVE);
        assert!(candidate.archive.url.as_str().ends_with(ARCHIVE));
        assert_eq!(candidate.manifest.name, MANIFEST);
        assert!(
            candidate
                .archive
                .ensure(6, parse_hash(HEX).unwrap())
                .is_ok()
        );
        assert!(candidate.archive.ensure(6, [0; 32]).is_err());
        assert!(
            candidate
                .archive
                .ensure(7, parse_hash(HEX).unwrap())
                .is_err()
        );
        for v in ["0.4.10", "0.5.0"] {
            assert!(Candidate::from_release(metadata(), Version::parse(v).unwrap()).is_err());
        }

        let mut bad = metadata();
        bad.assets[0].name = "sage-0.4.10-aarch64-macos.tar.gz".into();
        assert!(Candidate::from_release(bad, this()).is_err());
        let mut bad = metadata();
        bad.assets[0].browser_download_url = "https://example.com/sage.exe".into();
        assert!(Candidate::from_release(bad, this()).is_err());
        let mut bad = metadata();
        bad.assets[1].digest = None;
        assert!(Candidate::from_release(bad, this()).is_err());
        let mut bad = metadata();
        bad.immutable = false;
        assert!(Candidate::from_release(bad, this()).is_err());
        let mut bad = metadata();
        bad.author.login = "another-publisher".into();
        assert!(Candidate::from_release(bad, this()).is_err());
        let mut bad = metadata();
        bad.assets[0].size = MAX_ARCHIVE + 1;
        assert!(Candidate::from_release(bad, this()).is_err());
    }

    #[test]
    fn only_a_unique_exact_checksum_is_accepted() {
        let row = format!("{HEX}  {ARCHIVE}\n");
        assert_eq!(
            checksum(row.as_bytes(), ARCHIVE).unwrap(),
            parse_hash(HEX).unwrap()
        );
        assert!(checksum(row.as_bytes(), "other.zip").is_err());
        assert!(checksum(row.repeat(2).as_bytes(), ARCHIVE).is_err());
        assert!(checksum(format!("bad-hash  {ARCHIVE}\r\n").as_bytes(), ARCHIVE).is_err());
    }

    fn zip_member(name: &str) -> Cursor<Vec<u8>> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&pe(0x8664)).unwrap();
        zip.finish().unwrap()
    }

    #[test]
    fn extract_only_the_expected_member_and_validate_machine() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("candidate.exe");
        for name in [
            "../sage.exe",
            "sage-0.4.10-aarch64-windows/sage.exe",
            "sage.exe",
        ] {
            assert!(extract(zip_member(name), MEMBER, &image).is_err());
            assert!(!image.exists());
        }
        extract(zip_member(MEMBER), MEMBER, &image).unwrap();
        windows_pe(&image).unwrap();
        std::fs::write(&image, pe(0xaa64)).unwrap();
        assert!(windows_pe(&image).is_err());
    }

    #[test]
    fn disposable_target_changes_only_after_every_identity_matches() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sage.exe");
        let rollback = dir.path().join("rollback.exe");
        let image = dir.path().join("candidate.exe");
        let old_body = b"stand-in old Sage";
        let new_body = pe(0x8664);
        for p in [&target, &rollback] {
            std::fs::write(p, old_body).unwrap();
        }
        std::fs::write(&image, &new_body).unwrap();
        let before = hash_file(&target).unwrap();
        let after = hash_file(&image).unwrap();
        assert!(replace_verified(&target, &rollback, &image, before, [0; 32]).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), old_body);
        std::fs::write(&rollback, "not the rollback binary").unwrap();
        assert!(replace_verified(&target, &rollback, &image, before, after).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), old_body);
        std::fs::write(&rollback, old_body).unwrap();
        std::fs::write(&target, b"someone changed Sage").unwrap();
        assert!(replace_verified(&target, &rollback, &image, before, after).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"someone changed Sage");
        std::fs::write(&target, old_body).unwrap();
        replace_verified(&target, &rollback, &image, before, after).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), new_body);
        assert_eq!(std::fs::read(&rollback).unwrap(), old_body);
    }
}
