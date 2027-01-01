//! Starting PhotoCraft with the control channel switched on (BUILD_PLAN §11.3).

use crate::client::PcClient;
use crate::config::LinkConfig;
use anyhow::{bail, Context, Result};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// What [`start_linked`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Started {
    /// A linked PhotoCraft was already answering on the configured port.
    AlreadyRunning,
    /// A new PhotoCraft window was started (the port may have changed; the config was saved).
    Started { port: u16 },
}

/// True when a linked PhotoCraft answers and accepts our token.
pub fn is_linked_running(cfg: &LinkConfig) -> bool {
    PcClient::connect(cfg).is_ok()
}

/// Starts PhotoCraft linked to the azo apps unless it is already running. Tries the configured port, then the
/// next ten ports if PhotoCraft exits because the port is busy. Saves the config.
pub fn start_linked(cfg: &mut LinkConfig) -> Result<Started> {
    if is_linked_running(cfg) {
        return Ok(Started::AlreadyRunning);
    }
    let port = start_new(cfg)?;
    cfg.save()?;
    Ok(Started::Started { port })
}

/// Why PhotoCraft exited with code 2, judged by what it wrote to its error output.
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    /// PhotoCraft 0.25 and later refuse a token file that other accounts can read.
    TokenFile,
    /// Anything else, normally a busy port.
    Other,
}

fn refusal(stderr: &str) -> Refusal {
    if stderr.contains("token file") {
        Refusal::TokenFile
    } else {
        Refusal::Other
    }
}

/// PhotoCraft's own explanation: its last `photocraft: …` line.
fn reason(stderr: &str) -> Option<&str> {
    stderr
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("photocraft: "))
}

/// Starts a new linked PhotoCraft and returns its port. Changes `cfg.port`, but does not save.
fn start_new(cfg: &mut LinkConfig) -> Result<u16> {
    let exe = cfg
        .photocraft()
        .context("PhotoCraft was not found. Set its path in link.json (photocraft_exe).")?;
    std::fs::create_dir_all(&cfg.exchange_dir)?;
    if let Some(dir) = cfg.token_file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // PhotoCraft's error output goes to a file (emptied at every start): it outlives us, so a pipe would break.
    let err_path = cfg.token_file.with_file_name("photocraft-start.txt");
    let first = cfg.port;
    let mut port = first;
    let mut token_replaced = false;
    let mut last_reason = String::new();
    while port <= first.saturating_add(10) {
        cfg.port = port;
        let err_out = std::fs::File::create(&err_path)
            .map(std::process::Stdio::from)
            .unwrap_or_else(|_| std::process::Stdio::null());
        // --new-instance: otherwise a PhotoCraft that is already open (without the link) would receive
        // the request and ignore the control flags.
        let mut child = Command::new(&exe)
            .arg("--new-instance")
            .arg("--control")
            .arg(port.to_string())
            .arg("--control-token-file")
            .arg(&cfg.token_file)
            .arg("--automation-read-root")
            .arg(&cfg.exchange_dir)
            // Photos handed to the launcher (for example by LightCraft's "Edit in PhotoCraft") can be
            // anywhere: let `app.open` read from every drive.
            .args(
                drive_roots()
                    .iter()
                    .flat_map(|r| [OsStr::new("--automation-read-root"), r.as_os_str()]),
            )
            // PhotoCraft keeps an opened photo's file (so File > Save writes back to it) only when the
            // photo lies inside the write root, and it takes just one write root. So the write root is
            // the whole drive of the exchange folder (the user agreed): photos on that drive save in place.
            .arg("--automation-write-root")
            .arg(write_root(&cfg.exchange_dir))
            // PhotoCraft outlives us: it must not hold our console or output pipes open.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(err_out)
            .spawn()
            .with_context(|| format!("cannot start {}", exe.display()))?;
        let start = Instant::now();
        let mut exited = false;
        while start.elapsed() < Duration::from_secs(30) {
            if let Some(status) = child.try_wait()? {
                let text = std::fs::read(&err_path).unwrap_or_default();
                let text = String::from_utf8_lossy(&text);
                last_reason = reason(&text).unwrap_or("no reason given").to_owned();
                if status.code() != Some(2) {
                    bail!("PhotoCraft exited right away ({status}): {last_reason}");
                }
                exited = true;
                if refusal(&text) == Refusal::TokenFile {
                    if token_replaced {
                        bail!("PhotoCraft does not accept the link's token file: {last_reason}");
                    }
                    // Without the file PhotoCraft writes a new one with the permissions it wants. No linked
                    // PhotoCraft answers with the old token (checked by the caller), and the apps read the
                    // file again at every connection.
                    std::fs::remove_file(&cfg.token_file)
                        .with_context(|| format!("cannot replace {}", cfg.token_file.display()))?;
                    token_replaced = true;
                } else {
                    port += 1; // port in use → try the next one
                }
                break;
            }
            if is_linked_running(cfg) {
                return Ok(port);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if !exited {
            bail!("PhotoCraft started but its control channel did not answer within 30 s");
        }
    }
    bail!(
        "PhotoCraft did not start on any control port between {first} and {}: {last_reason}",
        first.saturating_add(10)
    )
}

/// The roots of all drives (Windows: every existing `X:\`; elsewhere `/`).
pub fn drive_roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        (b'A'..=b'Z')
            .map(|d| PathBuf::from(format!("{}:\\", d as char)))
            .filter(|p| p.exists())
            .collect()
    } else {
        vec![PathBuf::from("/")]
    }
}

/// The automation write root for a linked PhotoCraft: the root of the drive that holds the exchange
/// folder (`C:\` for `C:\Users\…\exchange`; `/` elsewhere). Falls back to the folder itself.
pub fn write_root(exchange_dir: &Path) -> PathBuf {
    exchange_dir
        .ancestors()
        .last()
        .filter(|r| !r.as_os_str().is_empty() && exchange_dir.is_absolute())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| exchange_dir.to_path_buf())
}

/// Opens photos in the linked PhotoCraft as new tabs and brings its window to the front.
/// Returns lines describing what happened (for the launcher's log).
pub fn open_files(cfg: &LinkConfig, files: &[PathBuf]) -> Result<Vec<String>> {
    let mut report = Vec::new();
    if files.is_empty() {
        return Ok(report);
    }
    let mut c = PcClient::connect(cfg)?;
    let mut last = None;
    let mut last_path = None;
    for f in files {
        let path = std::path::absolute(f).unwrap_or_else(|_| f.clone());
        let r = c
            .call("app.open", serde_json::json!({ "path": path.to_string_lossy() }))
            .map_err(|e| {
                if e.to_string().contains("read root") {
                    anyhow::anyhow!(
                        "This PhotoCraft window was started by an older azo app and may only open files from \
                         the exchange folder. Close PhotoCraft and try again."
                    )
                } else {
                    e
                }
            })
            .with_context(|| format!("cannot open {}", path.display()))?;
        report.push(format!("app.open {} -> {r}", path.display()));
        last = r["name"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| name_of(&path));
        last_path = r["path"].as_str().map(str::to_owned);
    }
    // A PhotoCraft that has just started may still be restoring unsaved documents from an earlier
    // session (`file.recover` jobs). Such a document has no file, and when it ends up in front the
    // user edits and saves the wrong tab ("Save" then asks for a path). So wait for those jobs and
    // make the photo we opened the active tab again.
    if let Some(p) = last_path {
        match activate_path(&mut c, &p, Duration::from_secs(8)) {
            Ok(()) => {}
            Err(e) => report.push(format!("activate failed: {e:#}")),
        }
    }
    // What PhotoCraft has open now: name, file and unsaved state of every tab.
    if let Ok(s) = c.session() {
        report.push(format!("active tab: {}", s["active"]));
        for d in s["documents"].as_array().into_iter().flatten() {
            report.push(format!(
                "  tab {}: {} file={} unsaved={}",
                d["index"], d["name"], d["path"], d["dirty"]
            ));
        }
    }
    let _ = c.call("ui.focus", serde_json::json!({}));
    if let Some(name) = last {
        let front = crate::cursor::raise_photocraft(&name);
        report.push(format!("window to front: {front}"));
    }
    Ok(report)
}

/// Waits (up to `wait`) until no PhotoCraft job is running, then activates the tab showing `path`.
fn activate_path(c: &mut PcClient, path: &str, wait: Duration) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < wait {
        let jobs = c.call("jobs.list", serde_json::json!({}))?;
        let busy = jobs["jobs"]
            .as_array()
            .is_some_and(|j| j.iter().any(|j| j["state"] != "done"));
        if !busy {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let s = c.session()?;
    let index = s["documents"]
        .as_array()
        .and_then(|d| d.iter().find(|d| d["path"].as_str() == Some(path)))
        .and_then(|d| d["index"].as_u64());
    if let Some(i) = index {
        if s["active"].as_u64() != Some(i) {
            c.exec("document.activate", serde_json::json!({ "document": i }))?;
        }
    }
    Ok(())
}

fn name_of(p: &Path) -> Option<String> {
    p.file_name().map(|n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_token_file_is_not_a_busy_port() {
        let token = "2027-01-01 INFO photocraft: start\nphotocraft: cannot configure control authentication: \
                     I/O: C:\\x\\pc.token: control token file can be reached by others: restrict it\n";
        assert_eq!(refusal(token), Refusal::TokenFile);
        assert!(reason(token).unwrap().starts_with("cannot configure"));
        assert_eq!(refusal("photocraft: address in use"), Refusal::Other);
        assert_eq!(reason(""), None);
    }

    /// Needs an installed PhotoCraft and opens its window. Run with PHOTOCRAFT_CONFIG_DIR set to an empty folder:
    /// `cargo test -p azo-link -- --ignored replaces_a_refused`.
    #[test]
    #[ignore]
    fn replaces_a_refused_token_file() {
        assert!(
            std::env::var_os("PHOTOCRAFT_CONFIG_DIR").is_some(),
            "set PHOTOCRAFT_CONFIG_DIR, so the real settings stay untouched"
        );
        let dir = std::env::temp_dir().join("azo-link-start-test");
        std::fs::create_dir_all(&dir).unwrap();
        let old = "ab".repeat(32);
        let mut cfg = LinkConfig {
            port: 47895,
            token_file: dir.join("pc.token"),
            exchange_dir: dir.join("exchange"),
            ..LinkConfig::load()
        };
        // An ordinary file: inherits permissions that let Administrators read it.
        let _ = std::fs::remove_file(&cfg.token_file);
        std::fs::write(&cfg.token_file, &old).unwrap();
        let port = start_new(&mut cfg).unwrap();
        assert_eq!(port, 47895, "the port was never the problem");
        assert!(is_linked_running(&cfg));
        assert_ne!(cfg.read_token().unwrap(), old);
    }

    #[test]
    fn write_root_is_the_drive_of_the_exchange_folder() {
        if cfg!(windows) {
            let ex =
                Path::new(r"C:\Users\someone\AppData\Roaming\silverazo\Silverazo\data\exchange");
            assert_eq!(write_root(ex), PathBuf::from(r"C:\"));
        } else {
            assert_eq!(
                write_root(Path::new("/home/someone/.local/share/silverazo/exchange")),
                PathBuf::from("/")
            );
        }
        // A relative folder (never used in practice) stays as it is.
        assert_eq!(write_root(Path::new("exchange")), PathBuf::from("exchange"));
    }
}
