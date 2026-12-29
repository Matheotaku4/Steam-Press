//! Import a local Steam installation without downloading it again.

use crate::acf::{self, AcfDepot, AcfJob, SharedDepot};
use crate::archive;
use crate::config::{Paths, Settings};
use crate::depots::{self, DepotNames};
use crate::events::{EventSink, FinishStatus, PackEvent, Stage};
use crate::naming;
use crate::pack::{compress_directory, CompressOutcome, PackStatus, PipelineError};
use crate::platform::Platform;
use crate::steam::{AppInfo, StoreInfo};
use crate::template::{self, TemplateData, TemplateDepot};
use crate::vdf;
use crate::verify::{self, Inventory, VerifyError};
use chrono::Utc;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub settings: Settings,
    pub paths: Paths,
    /// Game folder inside a Steam library: `steamapps/common/<game>`.
    pub source: PathBuf,
    pub appid: String,
    pub branch: String,
    /// Detected from the official executables when absent.
    pub platform: Option<Platform>,
    pub name: Option<String>,
    pub fresh: bool,
    /// Directories searched for depot manifests before Steam's own.
    pub depotcaches: Vec<PathBuf>,
    pub depot_names: DepotNames,
}

#[derive(Debug, Clone)]
pub struct ImportOutcome {
    pub status: PackStatus,
    pub stem: String,
    pub output: Option<PathBuf>,
    pub manifest: Option<PathBuf>,
    pub copied_bytes: u64,
    pub verified_files: usize,
    /// Files left out because no official manifest lists them.
    pub skipped_files: usize,
    pub duration: Duration,
}

impl ImportOutcome {
    pub fn skipped(stem: String, output: PathBuf, duration: Duration) -> Self {
        Self {
            status: PackStatus::Skipped,
            stem,
            output: Some(output),
            manifest: None,
            copied_bytes: 0,
            verified_files: 0,
            skipped_files: 0,
            duration,
        }
    }
}

/// What Steam recorded about an installed game.
struct Installation {
    name: String,
    install_dir: String,
    build_id: String,
    branch: Option<String>,
    /// Depot, manifest and optional DLC app.
    depots: Vec<(String, String, Option<String>)>,
    shared_depots: Vec<SharedDepot>,
    steamapps: PathBuf,
}

impl Installation {
    fn read(source: &Path, appid: &str) -> Result<Self, String> {
        let source =
            fs::canonicalize(source).map_err(|error| format!("{}: {error}", source.display()))?;
        let common = source.parent().filter(|parent| parent.ends_with("common"));
        let steamapps = common.and_then(Path::parent).ok_or_else(|| {
            format!(
                "{} is not a game folder of a Steam library (steamapps/common/<game>)",
                source.display()
            )
        })?;
        let path = steamapps.join(format!("appmanifest_{appid}.acf"));
        let manifest = acf::validate_manifest(&path)
            .map_err(|error| format!("app manifest {}: {error}", path.display()))?;
        let install_dir = manifest.installdir.unwrap_or_default();
        let folder = source.file_name().unwrap_or_default().to_string_lossy();
        if install_dir != folder {
            return Err(format!(
                "app {appid} is installed in {install_dir:?}, not in {folder:?}"
            ));
        }

        let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
        let root = vdf::parse(&text)?;
        let state = root
            .get("AppState")
            .ok_or("app manifest without an AppState section")?;
        if state.get_str("StateFlags") != Some("4") {
            return Err(
                "Steam has not finished installing or updating this game; let it finish first"
                    .to_string(),
            );
        }
        let recorded = state.get("InstalledDepots");
        let shared_depots = state
            .get("SharedDepots")
            .and_then(vdf::Value::as_object)
            .unwrap_or_default()
            .iter()
            .filter_map(|(depot_id, owner)| {
                Some(SharedDepot {
                    depot_id: depot_id.clone(),
                    owner_appid: owner.as_str()?.to_string(),
                    manifest_id: String::new(),
                    size: 0,
                })
            })
            .collect();
        Ok(Self {
            name: manifest.name,
            install_dir,
            build_id: manifest.build_id,
            branch: ["UserConfig", "MountedConfig"]
                .iter()
                .filter_map(|section| state.get(section)?.get_str("BetaKey"))
                .find(|branch| !branch.is_empty())
                .map(str::to_string),
            depots: manifest
                .installed_depots
                .into_iter()
                .map(|depot| {
                    let dlc = recorded
                        .and_then(|depots| depots.get(&depot.depot_id)?.get_str("dlcappid"))
                        .map(str::to_string);
                    (depot.depot_id, depot.manifest, dlc)
                })
                .collect(),
            shared_depots,
            steamapps: steamapps.to_path_buf(),
        })
    }
}

fn verification_error(error: VerifyError) -> PipelineError {
    match error {
        VerifyError::Cancelled => PipelineError::Invalid("import cancelled".to_string()),
        VerifyError::Failed(message) => PipelineError::Invalid(format!(
            "verification: {message}\nNothing was archived. If files are missing or modified, use \
             \"Verify integrity of game files\" in Steam, then try again."
        )),
    }
}

/// Picks the platform when the user did not: 64-bit wins when both exist.
fn detect_platform(found: &[Platform]) -> Result<Platform, String> {
    let undecided =
        || "the platform of this build cannot be determined; choose it with --os".to_string();
    let best = found
        .iter()
        .copied()
        .max_by_key(|platform| platform.bitness())
        .ok_or_else(undecided)?;
    if found
        .iter()
        .any(|platform| platform.steamcmd_platform() != best.steamcmd_platform())
    {
        return Err(undecided());
    }
    Ok(best)
}

/// Imports an installed game: only official files, each proven intact, with the
/// build and depots that Steam really installed.
pub fn import_local(
    options: &ImportOptions,
    sink: EventSink,
) -> Result<ImportOutcome, PipelineError> {
    // Online metadata is only used for descriptions; the import works without.
    let info = match crate::steam::fetch_app_info(&options.appid, &options.branch) {
        Ok(info) => Some(info),
        Err(error) => {
            sink.emit(PackEvent::Log(format!("Steam metadata warning: {error}")));
            None
        }
    };
    let store = crate::steam::fetch_store_info(&options.appid).ok();
    import_local_with_info(options, info, store, sink)
}

/// Testable import path with pre-fetched Steam metadata.
pub fn import_local_with_info(
    options: &ImportOptions,
    info: Option<AppInfo>,
    store: Option<StoreInfo>,
    sink: EventSink,
) -> Result<ImportOutcome, PipelineError> {
    let started = Instant::now();
    let installation =
        Installation::read(&options.source, &options.appid).map_err(PipelineError::Invalid)?;
    let branch = installation.branch.as_deref().unwrap_or("public");
    if !branch.eq_ignore_ascii_case(options.branch.trim()) {
        return Err(PipelineError::Invalid(format!(
            "the installed branch is {branch:?}, not {:?}; choose it with --branch",
            options.branch
        )));
    }

    let mut caches = options.depotcaches.clone();
    caches.push(installation.steamapps.join("depotcache"));
    if let Some(library) = installation.steamapps.parent() {
        caches.push(library.join("depotcache"));
    }
    caches.extend(verify::steam_depotcaches());
    let pairs: Vec<(String, String)> = installation
        .depots
        .iter()
        .map(|(depot, manifest, _)| (depot.clone(), manifest.clone()))
        .collect();
    let inventory = Inventory::load(&pairs, &caches).map_err(PipelineError::Invalid)?;

    let found = inventory.platforms(&options.source);
    let platform = match options.platform {
        Some(platform) => {
            if !found.is_empty()
                && !found
                    .iter()
                    .any(|found| found.steamcmd_platform() == platform.steamcmd_platform())
            {
                sink.emit(PackEvent::Log(format!(
                    "Warning: labelled {}, but the executables are for {}",
                    platform.label(),
                    found[0].label()
                )));
            }
            platform
        }
        None => detect_platform(&found).map_err(PipelineError::Invalid)?,
    };

    let name = options
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| installation.name.clone());
    let install_dir = installation.install_dir.clone();
    let build_id = installation.build_id.clone();
    let stem = naming::output_stem(&name, &build_id, platform, &options.branch);
    let output_dir = options.settings.output_dir(&options.paths);
    fs::create_dir_all(&output_dir).map_err(|error| PipelineError::Io(error.to_string()))?;

    if let Ok(parts) = archive::archive_parts(&output_dir, &stem, options.settings.compressor) {
        if !parts.is_empty() {
            return Ok(ImportOutcome::skipped(
                stem.clone(),
                archive::archive_path(&output_dir, &stem, options.settings.compressor),
                started.elapsed(),
            ));
        }
    }

    sink.emit(PackEvent::Stage {
        job: stem.clone(),
        stage: Stage::Preflight,
        message: format!("Importing {}", options.source.display()),
    });

    let work_dir = options.paths.work_dir.join(format!("{stem}.import"));
    if options.fresh && work_dir.exists() {
        fs::remove_dir_all(&work_dir).map_err(|error| PipelineError::Io(error.to_string()))?;
    }
    let temp = work_dir.join("temp");
    let install_path = temp.join("steamapps/common").join(&install_dir);
    if temp.exists() {
        fs::remove_dir_all(&temp).map_err(|error| PipelineError::Io(error.to_string()))?;
    }
    fs::create_dir_all(&install_path).map_err(|error| PipelineError::Io(error.to_string()))?;

    sink.emit(PackEvent::Stage {
        job: stem.clone(),
        stage: Stage::Verify,
        message: "Copying the official files and checking them against the Steam manifests"
            .to_string(),
    });
    if let Err(error) = inventory.copy_verified(
        &options.source,
        &install_path,
        &crate::events::CancellationToken::new(),
    ) {
        let _ = fs::remove_dir_all(&work_dir);
        return Err(verification_error(error));
    }
    inventory
        .save_manifests(&temp.join("depotcache"))
        .map_err(|error| PipelineError::Io(error.to_string()))?;
    let unexpected = inventory
        .unexpected_files(&options.source)
        .map_err(|error| PipelineError::Io(error.to_string()))?;
    let copied_bytes = inventory.total_size();
    sink.emit(PackEvent::Log(format!(
        "Verified {} files from {} depots",
        inventory.entries.len(),
        inventory.depots.len()
    )));
    if !unexpected.is_empty() {
        sink.emit(PackEvent::Log(format!(
            "Left out {} files that are not part of the official build:\n{}",
            unexpected.len(),
            verify::summarize(&unexpected)
        )));
    }

    sink.emit(PackEvent::Stage {
        job: stem.clone(),
        stage: Stage::Manifest,
        message: "Generating clean manifests".to_string(),
    });

    // The redistributables are not in the game folder, so they are referenced
    // but not declared installed: Steam provides them.
    let acf_job = AcfJob {
        appid: options.appid.clone(),
        name: name.clone(),
        install_dir,
        build_id: build_id.clone(),
        size_on_disk: copied_bytes,
        depots: installation
            .depots
            .iter()
            .zip(&inventory.depots)
            .map(|((depot_id, manifest_id, dlc_appid), verified)| AcfDepot {
                depot_id: depot_id.clone(),
                manifest_id: manifest_id.clone(),
                size: verified.size,
                dlc_appid: dlc_appid.clone(),
            })
            .collect(),
        shared_depots: installation.shared_depots.clone(),
        install_scripts: Vec::new(),
    };
    acf::write_acf(&temp.join("steamapps"), &acf_job)
        .map_err(|error| PipelineError::Archive(format!("manifest: {error}")))?;

    sink.emit(PackEvent::Stage {
        job: stem.clone(),
        stage: Stage::Archive,
        message: "Creating the archive".to_string(),
    });
    let output = match compress_directory(
        &options.settings,
        &output_dir,
        &stem,
        &temp,
        &crate::events::CancellationToken::new(),
        &sink,
    )
    .map_err(|error| PipelineError::Invalid(error.to_string()))?
    {
        CompressOutcome::Done(path) => path,
        CompressOutcome::Cancelled => {
            return Err(PipelineError::Invalid("import cancelled".to_string()))
        }
    };

    sink.emit(PackEvent::Stage {
        job: stem.clone(),
        stage: Stage::Template,
        message: "Rendering release information".to_string(),
    });
    let relevant_depots: Vec<_> = info
        .as_ref()
        .map(|info| {
            info.depots
                .iter()
                .filter(|known| {
                    inventory
                        .depots
                        .iter()
                        .any(|depot| depot.depot_id == known.depot_id)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let dlc_names = crate::steam::resolve_dlc_names(&relevant_depots, &options.depot_names);

    let data = TemplateData {
        game_name: name.clone(),
        os: platform.os_tag().to_string(),
        branch: options.branch.clone(),
        build_id: build_id.clone(),
        // Steam only dates the current build.
        build_datetime: info
            .as_ref()
            .filter(|info| info.build_id == build_id)
            .and_then(|info| info.build_time)
            .map(template::format_utc_datetime)
            .unwrap_or_default(),
        upload_datetime: template::format_utc_datetime(Utc::now()),
        app_id: options.appid.clone(),
        description: store
            .as_ref()
            .map(|store| store.short_description.clone())
            .unwrap_or_default(),
        website: store.as_ref().and_then(|store| store.website.clone()),
        username: options.settings.uploader.clone(),
        filehost: options.settings.filehost.clone(),
        upload_date: Utc::now().format("%Y-%m-%d").to_string(),
        depots: inventory
            .depots
            .iter()
            .map(|depot| {
                let entry = info.as_ref().and_then(|info| {
                    info.depots
                        .iter()
                        .find(|known| known.depot_id == depot.depot_id)
                });
                TemplateDepot {
                    depot_id: depot.depot_id.clone(),
                    depot_name: depots::resolve_depot_name(
                        &depot.depot_id,
                        &options.depot_names,
                        entry,
                        &name,
                        &dlc_names,
                    ),
                    manifest_id: depot.manifest_id.clone(),
                }
            })
            .collect(),
    };
    let custom_template = options
        .settings
        .template
        .as_ref()
        .and_then(|path| fs::read_to_string(path).ok());
    template::write_info_files(
        &output_dir,
        &stem,
        &data,
        options.settings.upload_crew_mode,
        custom_template.as_deref(),
    )
    .map_err(PipelineError::Template)?;

    let manifest = if output.is_dir() {
        Some(output.join(format!("steamapps/appmanifest_{}.acf", options.appid)))
    } else {
        None
    };
    let _ = fs::remove_dir_all(&work_dir);
    sink.emit(PackEvent::Finished {
        job: stem.clone(),
        status: FinishStatus::Completed,
        outcome: "Imported from a local installation".to_string(),
        output: Some(output.clone()),
    });

    Ok(ImportOutcome {
        status: PackStatus::Completed,
        stem,
        output: Some(output),
        manifest,
        copied_bytes,
        verified_files: inventory.entries.len(),
        skipped_files: unexpected.len(),
        duration: started.elapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steam::DepotEntry;
    use crate::test_support::{temp_dir, write_manifest, ManifestFile};

    /// Metadata of a newer build than the installed one.
    fn newer_info() -> AppInfo {
        AppInfo {
            appid: "2379780".into(),
            name: "Balatro".into(),
            install_dir: Some("Balatro".into()),
            build_id: "99999999".into(),
            build_time: None,
            depots: vec![DepotEntry {
                depot_id: "2379781".into(),
                name: "Balatro".into(),
                manifest_id: "777".into(),
                dlc_appid: None,
                size_bytes: Some(4),
                shared_owner: None,
                os_list: None,
                os_arch: None,
                language: None,
            }],
        }
    }

    /// Steam library with one game and a mod.
    fn library(root: &Path) -> ImportOptions {
        let steamapps = root.join("library/steamapps");
        let source = steamapps.join("common/Balatro");
        fs::create_dir_all(source.join("mods")).unwrap();
        fs::write(source.join("Balatro.love"), b"game").unwrap();
        fs::write(source.join("mods/cheat.lua"), b"mod").unwrap();
        write_manifest(
            &root.join("library/depotcache"),
            2_379_781,
            4_851_806_656_204_679_952,
            &[ManifestFile::File("Balatro.love", b"game")],
        );
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/appmanifest_2379780.acf");
        fs::copy(fixture, steamapps.join("appmanifest_2379780.acf")).unwrap();
        ImportOptions {
            settings: Settings {
                output_dir: Some(root.join("outputs")),
                skip_compression: true,
                ..Default::default()
            },
            paths: Paths::under(root),
            source,
            appid: "2379780".into(),
            branch: "public".into(),
            platform: Some(Platform::Linux64),
            name: None,
            fresh: true,
            depotcaches: Vec::new(),
            depot_names: DepotNames::default(),
        }
    }

    fn import(options: &ImportOptions) -> Result<ImportOutcome, PipelineError> {
        import_local_with_info(options, Some(newer_info()), None, EventSink::noop())
    }

    fn edit_app_manifest(options: &ImportOptions, from: &str, to: &str) {
        let path = options
            .source
            .join("../../appmanifest_2379780.acf")
            .canonicalize()
            .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(from));
        fs::write(path, text.replace(from, to)).unwrap();
    }

    #[test]
    fn imports_only_official_files_with_the_installed_build() {
        let root = temp_dir("import-local");
        let outcome = import(&library(&root)).unwrap();
        assert!(matches!(outcome.status, PackStatus::Completed));
        assert_eq!(outcome.stem, "Balatro.Build.18674832.Linux64.public");
        assert_eq!(
            (
                outcome.copied_bytes,
                outcome.verified_files,
                outcome.skipped_files
            ),
            (4, 1, 1)
        );
        let output = outcome.output.unwrap();
        assert!(output
            .join("steamapps/common/Balatro/Balatro.love")
            .is_file());
        assert!(!output.join("steamapps/common/Balatro/mods").exists());
        assert!(output
            .join("depotcache/2379781_4851806656204679952.manifest")
            .is_file());
        let manifest =
            acf::validate_manifest(&output.join("steamapps/appmanifest_2379780.acf")).unwrap();
        assert_eq!(manifest.build_id, "18674832");
        assert_eq!(manifest.installed_depots[0].manifest, "4851806656204679952");
        assert!(!output.join("steamapps/appmanifest_228980.acf").exists());
    }

    #[test]
    fn refuses_a_modified_installation() {
        let root = temp_dir("import-modified");
        let options = library(&root);
        fs::write(options.source.join("Balatro.love"), b"hack").unwrap();
        let error = import(&options).unwrap_err().to_string();
        assert!(error.contains("Balatro.love: content differs"), "{error}");
        assert_eq!(fs::read_dir(root.join("outputs")).unwrap().count(), 0);
    }

    #[test]
    fn refuses_a_folder_outside_a_library_or_an_unfinished_update() {
        let root = temp_dir("import-refused");
        let mut options = library(&root);
        edit_app_manifest(
            &options,
            "\"StateFlags\"\t\t\"4\"",
            "\"StateFlags\"\t\t\"1030\"",
        );
        let error = import(&options).unwrap_err().to_string();
        assert!(error.contains("not finished"), "{error}");
        options.source = root.join("library");
        let error = import(&options).unwrap_err().to_string();
        assert!(error.contains("Steam library"), "{error}");
    }

    #[test]
    fn requires_the_installed_branch() {
        let root = temp_dir("import-branch");
        let mut options = library(&root);
        edit_app_manifest(
            &options,
            "\"UserConfig\"\n\t{",
            "\"UserConfig\"\n\t{\n\t\t\"BetaKey\"\t\t\"beta\"",
        );
        let error = import(&options).unwrap_err().to_string();
        assert!(error.contains("--branch"), "{error}");
        options.branch = "beta".into();
        assert!(import(&options).unwrap().stem.ends_with(".beta"));
    }

    #[test]
    fn detects_the_platform_only_when_it_is_certain() {
        use Platform::{Linux64, Win32, Win64};
        assert_eq!(detect_platform(&[Win32, Win64]), Ok(Win64));
        assert_eq!(detect_platform(&[Win32]), Ok(Win32));
        assert!(detect_platform(&[Win64, Linux64]).is_err());
        assert!(detect_platform(&[]).is_err());
    }
}
