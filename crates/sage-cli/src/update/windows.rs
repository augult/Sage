use super::{package, stable};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::{fs::OpenOptionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PREFIX: &str = ".sage-update-";
const ROLLBACK: &str = "sage-rollback.exe";
const IMAGE: &str = "sage-next.exe";
const PLAN: &str = "plan.json";
const RESULT: &str = "result.txt";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Serialize, Deserialize)]
struct Plan {
    version: String,
    old: [u8; 32],
    new: [u8; 32],
}

pub(super) struct Staged {
    dir: tempfile::TempDir,
    tag: String,
    old: [u8; 32],
    plan_hash: [u8; 32],
}

fn portable(exe: &Path) -> Result<PathBuf, String> {
    let exe = exe.canonicalize().map_err(|e| e.to_string())?;
    if !cfg!(target_arch = "x86_64") || exe.file_name().and_then(|n| n.to_str()) != Some("sage.exe")
    {
        return Err("this executable is not the x86_64 portable Sage CLI".into());
    }
    let parent = exe.parent().ok_or("the Sage executable has no folder")?;
    // Support the official ZIP folder and the per-user side-by-side SageLocal
    // launcher builds. Never write into a managed/installer directory by guess.
    let user_owned_zip = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .and_then(|p| p.canonicalize().ok())
        .and_then(|root| exe.strip_prefix(root).ok())
        .is_some_and(|p| {
            !p.components().any(|piece| {
                piece.as_os_str().to_str().is_some_and(|name| {
                    [
                        ".cargo",
                        "appdata",
                        "scoop",
                        "winget",
                        "chocolatey",
                        "windowsapps",
                    ]
                    .iter()
                    .any(|n| name.eq_ignore_ascii_case(n))
                })
            })
        })
        && !["SCOOP", "ChocolateyInstall"]
            .iter()
            .filter_map(std::env::var_os)
            .filter_map(|root| PathBuf::from(root).canonicalize().ok())
            .any(|managed| exe.starts_with(managed));
    let archive_layout = user_owned_zip
        && parent
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("sage-"))
            .and_then(|n| n.strip_suffix("-x86_64-windows"))
            .is_some_and(|v| stable(v).is_ok())
        && parent.join("README.md").is_file()
        && parent.join("LICENSE").is_file();
    let local_layout = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .and_then(|p| p.join("SageLocal").join("builds").canonicalize().ok())
        .and_then(|p| exe.strip_prefix(p).ok())
        .is_some_and(|p| {
            let mut pieces = p.components();
            pieces.next().is_some()
                && pieces.next().is_some_and(|p| p.as_os_str() == "bin")
                && pieces.next().is_some_and(|p| p.as_os_str() == "sage.exe")
                && pieces.next().is_none()
        });
    if archive_layout || local_layout {
        Ok(exe)
    } else {
        Err("this Sage install is not a recognized portable CLI layout".into())
    }
}

pub(super) fn portable_current_exe() -> Result<PathBuf, String> {
    portable(&std::env::current_exe().map_err(|e| e.to_string())?)
}

pub(super) async fn stage(candidate: &package::Candidate, target: &Path) -> Result<Staged, String> {
    let exe = portable_current_exe()?;
    if exe != target || candidate.version <= stable(env!("CARGO_PKG_VERSION"))? {
        return Err("Sage changed since preview; check /update again".into());
    }
    let dir = tempfile::Builder::new()
        .prefix(PREFIX)
        .tempdir_in(exe.parent().ok_or("missing Sage directory")?)
        .map_err(|e| e.to_string())?;
    let mut origin = dir.path().join(IMAGE).into_os_string();
    let new = candidate.download(Path::new(&origin)).await?;
    // The distributions are checksummed, not Authenticode-signed. Preserve
    // normal Windows download-origin checks rather than bypassing them.
    origin.push(":Zone.Identifier");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(Path::new(&origin))
        .and_then(|mut file| {
            file.write_all(
                format!(
                    "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={}/tag/{}\r\n",
                    super::DOWNLOADS,
                    candidate.tag
                )
                .as_bytes(),
            )
        })
        .map_err(|e| format!("could not mark the Windows download origin: {e}"))?;
    let rollback = dir.path().join(ROLLBACK);
    let old = package::hash_file(&exe)?;
    fs::copy(&exe, &rollback).map_err(|e| format!("could not make a rollback copy: {e}"))?;
    if package::hash_file(&rollback)? != old {
        return Err("rollback copy did not match the running executable".into());
    }
    let body = serde_json::to_vec(&Plan {
        version: candidate.version.to_string(),
        old,
        new,
    })
    .map_err(|e| e.to_string())?;
    let mut plan = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.path().join(PLAN))
        .map_err(|e| e.to_string())?;
    plan.write_all(&body)
        .and_then(|_| plan.sync_all())
        .map_err(|e| e.to_string())?;
    Ok(Staged {
        dir,
        tag: candidate.tag.clone(),
        old,
        plan_hash: package::hash_bytes(&body),
    })
}

impl Staged {
    pub fn tag(&self) -> &str {
        &self.tag
    }

    pub fn launch(self) -> Result<String, String> {
        let rollback = self.dir.path().join(ROLLBACK);
        // Keep this copy read-only against other processes through CreateProcess.
        // Never start bytes that have changed since we copied the running Sage.
        let mut locked = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&rollback)
            .map_err(|e| format!("could not lock the update helper: {e}"))?;
        if package::hash_reader(&mut locked).map_err(|e| e.to_string())? != self.old {
            return Err("rollback executable changed after staging; update discarded".into());
        }
        Command::new(&rollback)
            .arg("--apply-sage-update")
            .arg(std::process::id().to_string())
            .arg(hex::encode(self.plan_hash))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("could not start the update helper: {e}"))?;
        drop(locked);
        let path = self.dir.keep();
        Ok(format!(
            "Applying {} after this process exits. Rollback and update result: {}",
            self.tag,
            path.display()
        ))
    }
}

fn wait_for_exit(pid: u32) -> Result<(), String> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    if pid == 0 || pid == std::process::id() {
        return Err("invalid updater parent process".into());
    }
    // SAFETY: request only the right to wait. Close a valid handle once.
    unsafe {
        let handle = OpenProcess(0x0010_0000, 0, pid);
        if handle.is_null() {
            let error = std::io::Error::last_os_error();
            // The parent may have already exited before the helper was scheduled.
            return if error.raw_os_error() == Some(87) {
                Ok(())
            } else {
                Err(error.to_string())
            };
        }
        let result = WaitForSingleObject(handle, 60_000);
        CloseHandle(handle);
        if result == 0 {
            Ok(())
        } else {
            Err("Sage did not exit; update was not applied".into())
        }
    }
}

pub(super) fn helper(pid: &str, plan_hash: &str) -> Result<(), String> {
    let pid = pid.parse().map_err(|_| "invalid updater parent process")?;
    let plan_hash = package::parse_hash(plan_hash)?;
    let rollback = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let dir = rollback.parent().ok_or("missing staging folder")?;
    if rollback.file_name().and_then(|n| n.to_str()) != Some(ROLLBACK)
        || !dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(PREFIX))
    {
        return Err("this process is not a staged Sage helper".into());
    }
    let target = portable(
        &dir.parent()
            .ok_or("missing portable folder")?
            .join("sage.exe"),
    )?;
    if target.parent() != dir.parent() {
        return Err("the Sage executable is not beside the staging folder".into());
    }
    let result = (|| {
        let mut bytes = Vec::new();
        File::open(dir.join(PLAN))
            .and_then(|file| file.take(4097).read_to_end(&mut bytes))
            .map_err(|e| e.to_string())?;
        if bytes.len() > 4096 || package::hash_bytes(&bytes) != plan_hash {
            return Err("the update plan changed after staging".into());
        }
        let plan: Plan = serde_json::from_slice(&bytes).map_err(|_| "invalid update plan")?;
        let version = stable(&plan.version)?;
        if version <= stable(env!("CARGO_PKG_VERSION"))? {
            return Err("staged release is not newer".into());
        }
        wait_for_exit(pid)?;
        // Serialize the verify-and-replace across portable sessions targeting this binary.
        // Each helper checks the old hash under the lock, so it cannot overwrite an
        // intervening update with the older release it had previewed.
        let _lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(
                dir.parent()
                    .ok_or("missing portable folder")?
                    .join(".sage-update.lock"),
            )
            .map_err(|e| format!("could not lock the Sage install for update: {e}"))?;
        package::replace_verified(&target, &rollback, &dir.join(IMAGE), plan.old, plan.new)?;
        Ok(version)
    })();
    let note = match &result {
        Ok(version) => format!(
            "Updated to Sage {version}. The original executable is sage-rollback.exe in this folder."
        ),
        Err(reason) => {
            format!("Update was not applied: {reason}. The installed binary was left unchanged.")
        }
    };
    let _ = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(RESULT))
        .and_then(|mut out| out.write_all(note.as_bytes()));
    result.map(|_| ())
}
