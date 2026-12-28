//! Sign-in by scanning a QR code with the Steam mobile app.
//!
//! DepotDownloader runs the whole exchange and stores the resulting token
//! itself. Steam Press only learns the account name, never a password.

use super::depotdownloader::DepotDownloader;
use super::process::run_streaming;
use super::DownloadError;
use crate::config::{Paths, Settings};
use crate::events::{CancellationToken, EventSink, PackEvent};
use std::fs;
use std::process::Command;
use std::sync::Mutex;

/// Small free app: the sign-in needs one, but only its file list is fetched.
const PROBE_APPID: &str = "1007";

/// A square QR code, quiet zone included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrCode {
    side: usize,
    dark: Vec<bool>,
}

impl QrCode {
    pub fn side(&self) -> usize {
        self.side
    }

    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        x < self.side && self.dark.get(y * self.side + x) == Some(&true)
    }

    /// Text for a terminal. Colors are explicit, so that the code is dark on
    /// light whatever the theme, and each character holds two rows.
    pub fn to_ansi(&self) -> String {
        let color = |dark| if dark { 16 } else { 231 };
        let mut text = String::new();
        for y in (0..self.side).step_by(2) {
            for x in 0..self.side {
                text.push_str(&format!(
                    "\x1b[38;5;{};48;5;{}m\u{2580}",
                    color(self.is_dark(x, y)),
                    color(self.is_dark(x, y + 1))
                ));
            }
            text.push_str("\x1b[0m\n");
        }
        text
    }
}

/// Follows DepotDownloader's output, where each module is two characters wide.
#[derive(Default)]
struct Reader {
    rows: Option<Vec<Vec<bool>>>,
    account: Option<String>,
    last_line: String,
}

impl Reader {
    fn line(&mut self, line: &str) -> Option<QrCode> {
        if line.contains("sign in with this QR code") {
            self.rows = Some(Vec::new());
            return None;
        }
        if let Some(rows) = &mut self.rows {
            let row =
                parse_row(line).filter(|row| rows.first().is_none_or(|r| r.len() == row.len()));
            if let Some(row) = row {
                let side = row.len();
                rows.push(row);
                if rows.len() < side {
                    return None;
                }
                let dark = self.rows.take()?.concat();
                return Some(QrCode { side, dark });
            }
            self.rows = None;
        }
        if let Some(account) = signed_in_account(line) {
            self.account = Some(account.to_string());
        } else if !line.trim().is_empty() {
            self.last_line = line.trim().to_string();
        }
        None
    }
}

fn parse_row(line: &str) -> Option<Vec<bool>> {
    let cells: Vec<char> = line.chars().collect();
    // The smallest QR code has 21 modules.
    if cells.len() < 42 || !cells.len().is_multiple_of(2) {
        return None;
    }
    cells
        .chunks(2)
        .map(|pair| match pair {
            ['\u{2588}', '\u{2588}'] => Some(true),
            [' ', ' '] => Some(false),
            _ => None,
        })
        .collect()
}

fn signed_in_account(line: &str) -> Option<&str> {
    let account = line
        .trim()
        .strip_prefix("Success! Next time you can login with -username ")?
        .strip_suffix(" -remember-password instead of -qr.")?;
    let valid = !account.is_empty()
        && account
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte));
    valid.then_some(account)
}

/// Runs the sign-in and returns the account name. `on_code` receives the code
/// to scan, then a new one each time Steam renews it.
pub fn sign_in(
    settings: &Settings,
    paths: &Paths,
    cancel: &CancellationToken,
    on_code: impl Fn(QrCode) + Send + Sync + 'static,
) -> Result<String, DownloadError> {
    let binary = DepotDownloader::from_settings(settings).locate()?;
    let directory = paths
        .work_dir
        .join(format!(".steam-press-qr-{}", std::process::id()));
    fs::create_dir_all(&directory)
        .map_err(|error| DownloadError::Failed(format!("work directory: {error}")))?;

    let mut command = Command::new(binary);
    command
        .args(["-app", PROBE_APPID, "-manifest-only"])
        .args(["-qr", "-remember-password", "-dir"])
        .arg(&directory)
        .current_dir(&directory);

    let reader = std::sync::Arc::new(Mutex::new(Reader::default()));
    let shared = reader.clone();
    let sink = EventSink::new(move |event| {
        if let PackEvent::Log(line) = event {
            let code = shared.lock().ok().and_then(|mut reader| reader.line(&line));
            if let Some(code) = code {
                on_code(code);
            }
        }
    });
    let result = run_streaming(command, cancel, &sink);
    let _ = fs::remove_dir_all(&directory);
    result?;

    let reader = reader
        .lock()
        .map_err(|_| DownloadError::Failed("QR sign-in was interrupted".to_string()))?;
    // The exit code only tells whether the account can use the probe app.
    reader.account.clone().ok_or_else(|| {
        DownloadError::Failed(format!("QR sign-in did not complete: {}", reader.last_line))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 21 modules with a dark diagonal, as DepotDownloader prints it.
    fn printed_code() -> Vec<String> {
        (0..21)
            .map(|y| {
                (0..21)
                    .map(|x| if x == y { "\u{2588}\u{2588}" } else { "  " })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn reads_each_code_and_the_account() {
        let mut reader = Reader::default();
        for _ in 0..2 {
            assert!(reader
                .line("Use the Steam Mobile App to sign in with this QR code:")
                .is_none());
            let codes: Vec<_> = printed_code()
                .iter()
                .filter_map(|line| reader.line(line))
                .collect();
            assert_eq!(codes.len(), 1);
            assert_eq!(codes[0].side(), 21);
            assert!(codes[0].is_dark(3, 3) && !codes[0].is_dark(3, 4));
            assert_eq!(codes[0].to_ansi().lines().count(), 11);
            assert!(reader.line("The QR code has changed:").is_none());
        }
        reader.line("Success! Next time you can login with -username al_ice -remember-password instead of -qr.");
        assert_eq!(reader.account.as_deref(), Some("al_ice"));
    }

    #[test]
    fn ignores_incomplete_codes_and_odd_accounts() {
        let mut reader = Reader::default();
        reader.line("Use the Steam Mobile App to sign in with this QR code:");
        reader.line(&printed_code()[0]);
        assert!(reader.line("Disconnected from Steam").is_none());
        assert!(reader.rows.is_none());
        assert_eq!(reader.last_line, "Disconnected from Steam");
        assert!(signed_in_account(
            "Success! Next time you can login with -username a b -remember-password instead of -qr."
        )
        .is_none());
    }

    #[cfg(unix)]
    #[test]
    fn signs_in_through_a_fake_sidecar() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::test_support::temp_dir("qr-login");
        let script = dir.join("fake-DepotDownloader.sh");
        let settings = Settings {
            depotdownloader_path: Some(script.clone()),
            ..Default::default()
        };
        let run = |ending: &str| {
            let body = format!(
                "#!/bin/sh\ncase \"$*\" in *'-qr -remember-password'*) ;; *) exit 9 ;; esac\necho 'Use the Steam Mobile App to sign in with this QR code:'\ncat <<'QR'\n{}\nQR\necho '{ending}'\nexit 1\n",
                printed_code().join("\n")
            );
            fs::write(&script, body).unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            let (sender, receiver) = std::sync::mpsc::channel();
            let result = sign_in(
                &settings,
                &Paths::under(&dir),
                &CancellationToken::new(),
                move |code| sender.send(code).unwrap(),
            );
            (result, receiver.try_iter().count())
        };
        assert_eq!(
            run("Success! Next time you can login with -username alice -remember-password instead of -qr."),
            (Ok("alice".to_string()), 1)
        );
        let (result, codes) = run("Failed to authenticate with Steam: expired");
        assert_eq!(codes, 1);
        assert!(result.unwrap_err().to_string().contains("expired"));
    }
}
