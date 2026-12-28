use crate::Cli;
use steam_press_core::config::{Paths, Settings};
use steam_press_core::credentials::{CredentialStore, SavedCredentials};
use steam_press_core::depots::DepotNames;
use steam_press_core::downloader::{Credentials, DownloaderKind};
use steam_press_core::events::{EventSink, FinishStatus, PackEvent};

pub fn paths(cli: &Cli) -> Paths {
    let mut paths = Paths::discover();
    if let Some(config_dir) = &cli.config_dir {
        paths.config_dir = config_dir.clone();
    }
    if let Some(work_dir) = &cli.work_dir {
        paths.work_dir = work_dir.clone();
    }
    if let Some(output) = &cli.output {
        paths.output_dir = output.clone();
    }
    paths
}

pub fn load_settings(cli: &Cli) -> Result<(Paths, Settings), String> {
    let mut paths = paths(cli);
    paths
        .ensure()
        .map_err(|error| format!("directories: {error}"))?;
    let mut settings = Settings::load(&paths);
    if let Some(output) = &cli.output {
        settings.output_dir = Some(output.clone());
    }
    if cli.work_dir.is_none() {
        settings.apply(&mut paths);
        std::fs::create_dir_all(&paths.work_dir)
            .map_err(|error| format!("{}: {error}", paths.work_dir.display()))?;
    }
    Ok((paths, settings))
}

pub fn save_credentials(
    paths: &Paths,
    settings: &Settings,
    username: &str,
    password: Option<&str>,
    qr_session: bool,
) -> Result<(), String> {
    let store = CredentialStore::new(paths);
    store.save(
        &SavedCredentials {
            username: username.to_string(),
            password: password.map(str::to_string),
            qr_session,
        },
        &settings.key,
    )
}

pub fn credentials(
    paths: &Paths,
    settings: &Settings,
    anonymous: bool,
) -> Result<Credentials, String> {
    if anonymous {
        return Ok(Credentials::anonymous());
    }
    match CredentialStore::new(paths).load(&settings.key)? {
        Some(saved) => Ok(Credentials {
            username: saved.username,
            password: saved.password,
            qr_session: saved.qr_session,
        }),
        None => Err("no saved credentials: run `steam-press login` or use --anonymous".to_string()),
    }
}

/// The engine asked for, or the preferred one when the account allows it.
pub fn engine(
    credentials: &Credentials,
    settings: &Settings,
    requested: Option<DownloaderKind>,
) -> Result<DownloaderKind, String> {
    let preferred = settings.downloader.filter(|_| !credentials.qr_session);
    credentials.engine(requested.or(preferred))
}

pub fn depot_names(paths: &Paths) -> DepotNames {
    DepotNames::load(paths.depots_file()).unwrap_or_default()
}

pub fn event_sink(verbose: bool) -> EventSink {
    EventSink::new(move |event| match event {
        PackEvent::Stage { stage, message, .. } => {
            eprintln!("[{}] {message}", stage.label());
        }
        PackEvent::Progress {
            percent, message, ..
        } => match percent {
            Some(value) => eprintln!("  {:>5.1}% {message}", value * 100.0),
            None => eprintln!("  {message}"),
        },
        PackEvent::Log(line) => {
            if verbose {
                eprintln!("  {line}");
            }
        }
        PackEvent::Finished {
            status, outcome, ..
        } => {
            if status == FinishStatus::Failed {
                eprintln!("Failed: {outcome}");
            } else if verbose {
                eprintln!("{}: {outcome}", status.label());
            }
        }
    })
}

pub fn prompt(label: &str) -> Result<String, String> {
    use std::io::Write;
    print!("{label}");
    std::io::stdout()
        .flush()
        .map_err(|error| error.to_string())?;
    let mut value = String::new();
    std::io::stdin()
        .read_line(&mut value)
        .map_err(|error| error.to_string())?;
    Ok(value.trim().to_string())
}
