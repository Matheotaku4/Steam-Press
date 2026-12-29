//! Steam depot names (`depots.ini`, SteamDepotNames format).

use crate::steam::DepotEntry;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::time::Duration;

const DEPOT_NAMES_URL: &str =
    "https://raw.githubusercontent.com/Masquerade64/SteamDepotNames/main/depots.ini";
const USER_AGENT: &str = "SteamPress/0.1";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DepotNames {
    entries: BTreeMap<u32, String>,
}

impl DepotNames {
    pub fn parse(input: &str) -> Self {
        let mut entries = BTreeMap::new();
        let mut in_depots = true;

        for raw in input.lines() {
            let line = raw.trim().trim_start_matches('\u{feff}').trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
            {
                in_depots = name.trim().eq_ignore_ascii_case("depots");
                continue;
            }
            if !in_depots {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let Ok(depot_id) = key.trim().parse::<u32>() else {
                continue;
            };
            let name = value.trim();
            if name.is_empty() || name.eq_ignore_ascii_case("unknown") {
                continue;
            }
            entries.insert(depot_id, name.to_string());
        }

        Self { entries }
    }

    pub fn load(path: impl AsRef<Path>) -> std::io::Result<Self> {
        Ok(Self::parse(&fs::read_to_string(path)?))
    }

    pub fn save(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(path, self.to_ini_string())
    }

    pub fn get(&self, depot_id: &str) -> Option<&str> {
        depot_id
            .trim()
            .parse::<u32>()
            .ok()
            .and_then(|id| self.entries.get(&id))
            .map(String::as_str)
    }

    pub fn name_or<'a>(&'a self, depot_id: &str, fallback: &'a str) -> &'a str {
        self.get(depot_id).unwrap_or(fallback)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> impl Iterator<Item = (u32, &str)> {
        self.entries.iter().map(|(id, name)| (*id, name.as_str()))
    }

    /// Adds names that are absent locally. Returns how many were added.
    pub fn merge(&mut self, other: &DepotNames) -> usize {
        let mut added = 0;
        for (id, name) in &other.entries {
            if !self.entries.contains_key(id) {
                self.entries.insert(*id, name.clone());
                added += 1;
            }
        }
        added
    }

    pub fn to_ini_string(&self) -> String {
        let mut output = String::from("; steam-press-format=1\n[depots]\n");
        for (id, name) in &self.entries {
            output.push_str(&format!("{id} = {name}\n"));
        }
        output
    }

    pub fn from_url(url: &str) -> Result<Self, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|error| format!("HTTP client failed: {error}"))?;
        let response = client
            .get(url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .map_err(|error| format!("could not download depot names: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("depot names download: HTTP {}", response.status()));
        }
        let body = response
            .text()
            .map_err(|error| format!("could not read depot names: {error}"))?;
        Ok(Self::parse(&body))
    }

    pub fn from_official_source() -> Result<Self, String> {
        Self::from_url(DEPOT_NAMES_URL)
    }

    /// Merges the official SteamDepotNames list into the local map, preserving
    /// any local entries. Returns how many new entries were added.
    pub fn sync(&mut self) -> Result<usize, String> {
        let fresh = Self::from_official_source()?;
        Ok(self.merge(&fresh))
    }
}

/// Resolves a human-readable depot name, preferring `depots.ini`, then Steam's
/// depot name, then a resolved DLC title, and finally a synthesized label from
/// the app name and depot config (OS/arch/language).
pub fn resolve_depot_name(
    depot_id: &str,
    depot_names: &DepotNames,
    entry: Option<&DepotEntry>,
    app_name: &str,
    dlc_names: &HashMap<String, String>,
) -> String {
    if let Some(name) = depot_names.get(depot_id) {
        return name.to_string();
    }
    if let Some(name) = entry
        .map(|entry| entry.name.trim())
        .filter(|name| !name.is_empty())
    {
        return name.to_string();
    }

    let dlc_name = entry
        .and_then(|entry| entry.dlc_appid.as_deref())
        .and_then(|dlc_id| dlc_names.get(dlc_id))
        .map(String::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());

    let (base, is_dlc) = match dlc_name {
        Some(name) => (name, true),
        None => {
            let trimmed = app_name.trim();
            if trimmed.is_empty() {
                return String::new();
            }
            (trimmed, false)
        }
    };

    let qualifiers = entry.map(format_depot_qualifiers).unwrap_or_default();
    if !qualifiers.is_empty() {
        format!("{base} ({qualifiers})")
    } else if is_dlc {
        base.to_string()
    } else {
        format!("{base} Content")
    }
}

fn format_depot_qualifiers(entry: &DepotEntry) -> String {
    let mut parts = Vec::new();
    if let Some(os_list) = entry.os_list.as_deref() {
        let os_label = os_list
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(format_os_name)
            .collect::<Vec<_>>()
            .join("/");
        if !os_label.is_empty() {
            match entry.os_arch.as_deref() {
                Some("64") => parts.push(format!("{os_label} 64-bit")),
                Some("32") => parts.push(format!("{os_label} 32-bit")),
                _ => parts.push(os_label),
            }
        }
    } else if let Some(arch) = entry.os_arch.as_deref() {
        match arch {
            "64" => parts.push("64-bit".to_string()),
            "32" => parts.push("32-bit".to_string()),
            _ => {}
        }
    }
    if let Some(language) = entry.language.as_deref() {
        let label = format_language_name(language);
        if !label.is_empty() {
            parts.push(label);
        }
    }
    parts.join(", ")
}

fn format_os_name(os: &str) -> String {
    match os.to_ascii_lowercase().as_str() {
        "windows" => "Windows".to_string(),
        "linux" => "Linux".to_string(),
        "macos" | "osx" => "macOS".to_string(),
        other => title_case(other),
    }
}

fn format_language_name(language: &str) -> String {
    match language.trim().to_ascii_lowercase().as_str() {
        "" => String::new(),
        "schinese" => "Simplified Chinese".to_string(),
        "tchinese" => "Traditional Chinese".to_string(),
        "koreana" | "korean" => "Korean".to_string(),
        "brazilian" => "Portuguese - Brazil".to_string(),
        "latam" => "Spanish - Latin America".to_string(),
        other => title_case(other),
    }
}

fn title_case(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

pub fn official_url() -> &'static str {
    DEPOT_NAMES_URL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_depot_names_and_merges_without_unknown() {
        let mut names = DepotNames::parse("[depots]\n10 = Counter-Strike\n11 = Unknown\n");
        assert_eq!(names.get("10"), Some("Counter-Strike"));
        assert!(names.get("11").is_none());

        let other = DepotNames::parse("[depots]\n10 = Other\n12 = New\n");
        assert_eq!(names.merge(&other), 1);
        assert_eq!(names.get("10"), Some("Counter-Strike"));
        assert_eq!(names.get("12"), Some("New"));
    }

    #[test]
    fn ignores_other_sections_and_comments() {
        let names =
            DepotNames::parse("; comment\n[metadata]\n10 = Wrong\n[depots]\n# note\n20 = Right\n");
        assert!(names.get("10").is_none());
        assert_eq!(names.get("20"), Some("Right"));
    }

    #[test]
    fn writes_a_sorted_supersteampacker_file() {
        let names = DepotNames::parse("[depots]\n20 = B\n10 = A\n");
        let text = names.to_ini_string();
        assert_eq!(text, "; steam-press-format=1\n[depots]\n10 = A\n20 = B\n");
        assert_eq!(DepotNames::parse(&text), names);
        let legacy = DepotNames::parse("[depots]\n10 = A\n20 = B\n");
        assert_eq!(legacy, names);
    }

    #[test]
    fn saves_and_loads_a_file() {
        let dir = crate::test_support::temp_dir("depots");
        let path = dir.join("depots.ini");
        let names = DepotNames::parse("[depots]\n10 = Counter-Strike\n");
        names.save(&path).unwrap();
        assert_eq!(DepotNames::load(&path).unwrap(), names);
    }

    #[test]
    fn resolves_names_from_ini_api_dlc_and_config_fallback() {
        let known = DepotNames::parse("[depots]\n392161 = X4: Foundations Main Data 1\n");
        let dlc_names = HashMap::from([("1990040".to_string(), "X4: Kingdom End".to_string())]);

        let base_entry = DepotEntry {
            depot_id: "4538081".into(),
            name: String::new(),
            manifest_id: "1".into(),
            dlc_appid: None,
            size_bytes: None,
            shared_owner: None,
            os_list: None,
            os_arch: None,
            language: None,
        };
        assert_eq!(
            resolve_depot_name(
                "4538081",
                &known,
                Some(&base_entry),
                "Kingdom Inc.",
                &dlc_names
            ),
            "Kingdom Inc. Content"
        );

        let os_lang_entry = DepotEntry {
            os_list: Some("linux".into()),
            os_arch: Some("64".into()),
            language: Some("schinese".into()),
            ..base_entry.clone()
        };
        assert_eq!(
            resolve_depot_name(
                "4538081",
                &known,
                Some(&os_lang_entry),
                "Kingdom Inc.",
                &dlc_names
            ),
            "Kingdom Inc. (Linux 64-bit, Simplified Chinese)"
        );

        let dlc_entry = DepotEntry {
            depot_id: "1990040".into(),
            dlc_appid: Some("1990040".into()),
            ..base_entry.clone()
        };
        assert_eq!(
            resolve_depot_name(
                "1990040",
                &known,
                Some(&dlc_entry),
                "X4: Foundations",
                &dlc_names
            ),
            "X4: Kingdom End"
        );

        assert_eq!(
            resolve_depot_name(
                "392161",
                &known,
                Some(&base_entry),
                "X4: Foundations",
                &dlc_names
            ),
            "X4: Foundations Main Data 1"
        );

        let named_entry = DepotEntry {
            name: "API Provided Name".into(),
            ..base_entry
        };
        assert_eq!(
            resolve_depot_name("999", &known, Some(&named_entry), "Game", &dlc_names),
            "API Provided Name"
        );
        assert_eq!(resolve_depot_name("999", &known, None, "", &dlc_names), "");
    }
}
