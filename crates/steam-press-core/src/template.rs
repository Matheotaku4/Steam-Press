//! cs.rin.ru release notes: built-in SuperSteamPacker renders and editable tokens.

use crate::steam::PatchNotes;
use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplateDepot {
    pub depot_id: String,
    pub depot_name: String,
    pub manifest_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplateData {
    pub game_name: String,
    pub os: String,
    pub branch: String,
    pub build_id: String,
    pub build_datetime: String,
    pub upload_datetime: String,
    pub app_id: String,
    pub description: String,
    pub website: Option<String>,
    pub username: String,
    pub filehost: String,
    pub upload_date: String,
    pub depots: Vec<TemplateDepot>,
    /// Pre-formatted phpBB patch notes (from Steam Community announcements).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_notes: Option<String>,
}

impl TemplateData {
    pub fn depot_lines(&self) -> Vec<String> {
        self.depots
            .iter()
            .map(|depot| {
                let name = if depot.depot_name.trim().is_empty() {
                    "DepotName"
                } else {
                    depot.depot_name.trim()
                };
                format!(
                    "{} - {} [Manifest {}]",
                    depot.depot_id, name, depot.manifest_id
                )
            })
            .collect()
    }

    fn depot_list(&self) -> String {
        self.depot_lines().join("\n")
    }

    pub fn primary_depot(&self) -> Option<&TemplateDepot> {
        self.depots.first()
    }

    fn display_name(&self) -> String {
        self.game_name.replace(['_', '.'], " ")
    }
}

/// `February 24, 2025 - 22:02:36 UTC`, the timestamp style used by templates.
pub fn format_utc_datetime(when: DateTime<Utc>) -> String {
    format!(
        "{} {}, {} - {:02}:{:02}:{:02} UTC",
        month_name(when.month()),
        when.day(),
        when.year(),
        when.hour(),
        when.minute(),
        when.second()
    )
}

fn month_name(month: u32) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "Unknown",
    }
}

fn missing_description() -> &'static str {
    "A description could not be found for this game. Please add this manually."
}

const STEAM_CLAN_IMAGE_URL: &str = "https://clan.fastly.steamstatic.com/images";

/// Extracts a double-quoted attribute value like `href="https://..."`.
fn extract_quoted_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let lower = attrs.to_ascii_lowercase();
    let needle = format!("{name}=\"");
    let start = lower.find(&needle)? + needle.len();
    let rest = &attrs[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

/// Converts Steam announcement BBCode into phpBB-friendly BBCode suitable for
/// cs.rin.ru posts. Standard phpBB tags and unrecognized bracketed text (such
/// as `[v1.2.3]`) are preserved verbatim.
pub fn steam_bbcode_to_phpbb(input: &str) -> String {
    let normalized = input
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace("{STEAM_CLAN_IMAGE}", STEAM_CLAN_IMAGE_URL)
        .replace("{STEAM_CLAN_LOC_IMAGE}", STEAM_CLAN_IMAGE_URL);

    let mut out = String::with_capacity(normalized.len());
    let mut rest = normalized.as_str();
    let mut skip_next_img_close = false;

    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let raw_tag = &after_open[..close];
        if raw_tag.contains('\n') || raw_tag.contains('[') {
            out.push('[');
            rest = after_open;
            continue;
        }
        rest = &after_open[close + 1..];

        let trimmed = raw_tag.trim();
        let (closing, body) = match trimmed.strip_prefix('/') {
            Some(inner) => (true, inner.trim()),
            None => (false, trimmed),
        };
        let split_at = body
            .find(|ch: char| ch == '=' || ch.is_ascii_whitespace())
            .unwrap_or(body.len());
        let name = body[..split_at].to_ascii_lowercase();
        let attr = &body[split_at..];

        if closing && name == "img" && skip_next_img_close {
            skip_next_img_close = false;
            continue;
        }
        skip_next_img_close = false;

        match (closing, name.as_str()) {
            (false, "h1") => out.push_str("[size=140][b]"),
            (true, "h1") => out.push_str("[/b][/size]\n"),
            (false, "h2") => out.push_str("[size=120][b]"),
            (true, "h2") => out.push_str("[/b][/size]\n"),
            (false, "h3") => out.push_str("[b]"),
            (true, "h3") => out.push_str("[/b]\n"),
            (false, "p") => {}
            (true, "p") => out.push('\n'),
            (false, "olist") => out.push_str("[list=1]"),
            (true, "olist") => out.push_str("[/list]"),
            (true, "*") => {}
            (false, "strike") => out.push_str("[s]"),
            (true, "strike") => out.push_str("[/s]"),
            (false, "hr") => out.push_str("\n---\n"),
            (true, "hr") => {}
            (false, "noparse") | (true, "noparse") | (false, "carousel") | (true, "carousel") => {}
            (false, "expand") => out.push_str("[spoiler]"),
            (true, "expand") => out.push_str("[/spoiler]"),
            (false, "previewyoutube") => {
                if let Some(value) = attr.strip_prefix('=') {
                    let id = value.split(';').next().unwrap_or("").trim();
                    if !id.is_empty() {
                        out.push_str(&format!("[url]https://www.youtube.com/watch?v={id}[/url]"));
                    }
                }
            }
            (true, "previewyoutube") => {}
            (false, "dynamiclink") => {
                if let Some(href) = extract_quoted_attr(attr, "href") {
                    if !href.is_empty() {
                        out.push_str(&format!("[url]{href}[/url]"));
                    }
                }
            }
            (true, "dynamiclink") => {}
            (false, "img") if !attr.trim().is_empty() => {
                if let Some(src) = extract_quoted_attr(attr, "src") {
                    if !src.is_empty() {
                        out.push_str(&format!("[img]{src}[/img]"));
                        skip_next_img_close = true;
                        continue;
                    }
                }
                out.push('[');
                out.push_str(raw_tag);
                out.push(']');
            }
            (false, "table") | (true, "table") | (false, "tr") | (false, "td") => {}
            (true, "tr") => out.push('\n'),
            (false, "th") => out.push_str("[b]"),
            (true, "th") => out.push_str("[/b] | "),
            (true, "td") => out.push_str(" | "),
            _ => {
                out.push('[');
                out.push_str(raw_tag);
                out.push(']');
            }
        }
    }
    out.push_str(rest);

    // Collapse runs of 3+ newlines into a single blank line.
    let mut collapsed = String::with_capacity(out.len());
    let mut blank_run = 0usize;
    for line in out.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !collapsed.is_empty() {
                collapsed.push('\n');
            }
        } else {
            if !collapsed.is_empty() {
                collapsed.push('\n');
            }
            blank_run = 0;
            collapsed.push_str(trimmed);
        }
    }
    collapsed.trim().to_string()
}

/// Formats Steam patch notes as phpBB BBCode ready to drop inside a spoiler.
pub fn format_patch_notes(notes: &PatchNotes) -> String {
    let mut header = String::new();
    if !notes.title.trim().is_empty() {
        header.push_str(&format!("[b]{}[/b]", notes.title.trim()));
    }
    if let Some(date) = notes.date {
        if !header.is_empty() {
            header.push(' ');
        }
        header.push_str(&format!("[i]({})[/i]", format_utc_datetime(date)));
    }
    let mut parts = Vec::new();
    if !header.is_empty() {
        parts.push(header);
    }
    if !notes.url.trim().is_empty() {
        parts.push(format!("[url]{}[/url]", notes.url.trim()));
    }
    let body = steam_bbcode_to_phpbb(&notes.contents);
    if !body.is_empty() {
        if !parts.is_empty() {
            parts.push(String::new());
        }
        parts.push(body);
    }
    parts.join("\n")
}

fn patch_notes_block(data: &TemplateData) -> String {
    let Some(notes) = data
        .patch_notes
        .as_deref()
        .map(str::trim)
        .filter(|notes| !notes.is_empty())
    else {
        return String::new();
    };
    format!("\n[spoiler=\"[color=white]Patch Notes[/color]\"]\n{notes}\n[/spoiler]\n")
}

pub fn render_builtin_rin(data: &TemplateData) -> String {
    let game = data.display_name();
    let patch_notes = patch_notes_block(data);
    format!(
        "[url=][color=white][b]{game} [{os}] [Branch: {branch}] (Clean Steam Files)[/b][/color][/url]\n\
[size=85][color=white][b]Version:[/b] [i]{date} [Build {build}][/i][/color][/size]\n\n\
[spoiler=\"[color=white]Depots & Manifests[/color]\"][code=text]{depots}[/code][/spoiler]{patch_notes}\
[color=white][b]Uploaded version:[/b] [i]{date} [Build {build}][/i][/color]",
        os = data.os,
        branch = data.branch,
        date = data.build_datetime,
        build = data.build_id,
        depots = data.depot_list(),
    )
}

pub fn render_builtin_crew(data: &TemplateData) -> String {
    let game = data.display_name();
    let description = if data.description.trim().is_empty() {
        missing_description()
    } else {
        data.description.trim()
    };
    let website_line = data
        .website
        .as_deref()
        .map(|website| format!("[url]{website}[/url]\n"))
        .unwrap_or_default();
    let host = data.filehost.trim();
    let uploader = data.username.trim();
    let patch_notes = patch_notes_block(data);

    format!(
        "[img]https://steamcdn-a.akamaihd.net/steam/apps/{appid}/header.jpg[/img]\n\n\n\
[color=red][b]About This Game:[/b][/color]\n\
[img]https://steamstore-a.akamaihd.net/public/images/v6/maincol_gradient_rule.png[/img]\n\
{description}\n\n\
[color=red][b]Official Site:[/b][/color]\n\
[url]https://store.steampowered.com/app/{appid}/[/url]\n\
{website_line}\n\
[color=red][b]Download Links:[/b][/color]\n\
[list][color=yellow][b]Mirror 1[/b][/color]\n\
[url=][color=cyan]{game}[/color] | [color=#FF8000]#UploadDate#[/color][/url] ({host}) [i]< uploaded by {uploader} / pw: {password} >[/i][/list]\n\n\n\
[color=red][b]{game}[/b][/color]\n\
[spoiler=\"[color=white]Depots & Manifests[/color]\"][code=text]{depots}[/code][/spoiler]{patch_notes}\
[color=white][b]Uploaded version:[/b] [i]{date} [Build {build}][/i][/color]",
        appid = data.app_id,
        game = game,
        host = host,
        uploader = uploader,
        password = "cs.rin.ru",
        depots = data.depot_list(),
        date = data.build_datetime,
        build = data.build_id,
    )
}

fn tokens(data: &TemplateData, depot: Option<&TemplateDepot>) -> Vec<(String, String)> {
    let primary = data.primary_depot();
    let mut tokens = vec![
        ("{{game_name}}".to_string(), data.game_name.clone()),
        ("{{os}}".to_string(), data.os.clone()),
        ("{{branch}}".to_string(), data.branch.clone()),
        ("{{build_id}}".to_string(), data.build_id.clone()),
        (
            "{{build_datetime_utc}}".to_string(),
            data.build_datetime.clone(),
        ),
        (
            "{{upload_datetime_utc}}".to_string(),
            data.upload_datetime.clone(),
        ),
        ("{{app_id}}".to_string(), data.app_id.clone()),
        ("{{description}}".to_string(), data.description.clone()),
        (
            "{{website}}".to_string(),
            data.website.clone().unwrap_or_default(),
        ),
        ("{{username}}".to_string(), data.username.clone()),
        ("{{filehost}}".to_string(), data.filehost.clone()),
        ("{{upload_date}}".to_string(), data.upload_date.clone()),
        ("{{depot_list}}".to_string(), data.depot_list()),
        (
            "{{patch_notes}}".to_string(),
            data.patch_notes.clone().unwrap_or_default(),
        ),
        (
            "{{primary_depot_id}}".to_string(),
            primary
                .map(|depot| depot.depot_id.clone())
                .unwrap_or_default(),
        ),
        (
            "{{primary_manifest_id}}".to_string(),
            primary
                .map(|depot| depot.manifest_id.clone())
                .unwrap_or_default(),
        ),
    ];

    if let Some(depot) = depot {
        tokens.push(("{{depot_id}}".to_string(), depot.depot_id.clone()));
        tokens.push(("{{depot_name}}".to_string(), depot.depot_name.clone()));
        tokens.push(("{{manifest_id}}".to_string(), depot.manifest_id.clone()));
    }

    tokens
}

fn replace_tokens(text: &str, data: &TemplateData, depot: Option<&TemplateDepot>) -> String {
    let mut output = text.to_string();
    for (token, value) in tokens(data, depot) {
        output = output.replace(&token, &value);
    }
    output
}

/// Renders an editable template. Unknown tokens are left untouched.
pub fn render_custom(template: &str, data: &TemplateData) -> String {
    const OPEN: &str = "{{#depots}}";
    const CLOSE: &str = "{{/depots}}";

    let Some(start) = template.find(OPEN) else {
        return replace_tokens(template, data, None);
    };
    let before = &template[..start];
    let after = &template[start + OPEN.len()..];
    let Some(end) = after.find(CLOSE) else {
        return replace_tokens(template, data, None);
    };

    let block = &after[..end];
    let tail = &after[end + CLOSE.len()..];
    let mut output = replace_tokens(before, data, None);
    for depot in &data.depots {
        output.push_str(&replace_tokens(block, data, Some(depot)));
    }
    output.push_str(&render_custom(tail, data));
    output
}

pub fn info_file_name(stem: &str, crew: bool) -> String {
    if crew {
        format!("[Upload Crew Info] {stem}.txt")
    } else {
        format!("[CS.RIN.RU Info] {stem}.txt")
    }
}

/// Writes the release notes next to the archive.
pub fn write_info_files(
    directory: &Path,
    stem: &str,
    data: &TemplateData,
    upload_crew: bool,
    custom_template: Option<&str>,
) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;

    let main_content = match custom_template {
        Some(template) => render_custom(template, data),
        None => render_builtin_rin(data),
    };
    let main_path = directory.join(info_file_name(stem, false));
    fs::write(&main_path, main_content).map_err(|error| error.to_string())?;

    let mut paths = vec![main_path];
    if upload_crew {
        let crew_path = directory.join(info_file_name(stem, true));
        fs::write(&crew_path, render_builtin_crew(data)).map_err(|error| error.to_string())?;
        paths.push(crew_path);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_template_data() -> TemplateData {
        TemplateData {
            game_name: "Balatro".into(),
            os: "Linux64".into(),
            branch: "public".into(),
            build_id: "18674832".into(),
            build_datetime: "February 24, 2025 - 18:21:58 UTC".into(),
            upload_datetime: "November 13, 2026 - 12:00:00 UTC".into(),
            app_id: "2379780".into(),
            description: "The poker roguelike.".into(),
            website: Some("https://www.playbalatro.com".into()),
            username: "alice".into(),
            filehost: "example.org".into(),
            upload_date: "2026-11-13".into(),
            depots: vec![TemplateDepot {
                depot_id: "2379781".into(),
                depot_name: "Balatro".into(),
                manifest_id: "4851806656204679952".into(),
            }],
            patch_notes: None,
        }
    }

    #[test]
    fn renders_supersteampacker_template() {
        let data = sample_template_data();
        let text = render_builtin_rin(&data);
        assert!(text.contains("[b]Balatro [Linux64] [Branch: public] (Clean Steam Files)[/b]"));
        assert!(text.contains("[Build 18674832]"));
        assert!(text.contains("2379781 - Balatro [Manifest 4851806656204679952]"));
    }

    #[test]
    fn renders_crew_template_with_store_data() {
        let text = render_builtin_crew(&sample_template_data());
        assert!(text.contains("apps/2379780/header.jpg"));
        assert!(text.contains("Official Site"));
        assert!(text.contains("https://www.playbalatro.com"));
        assert!(text.contains("uploaded by alice"));
    }

    #[test]
    fn renders_custom_tokens_and_depot_loop() {
        let data = sample_template_data();
        let template =
            "{{game_name}}/{{build_id}}\n{{#depots}}{{depot_id}}={{manifest_id}}\n{{/depots}}";
        assert_eq!(
            render_custom(template, &data),
            "Balatro/18674832\n2379781=4851806656204679952\n"
        );
    }

    #[test]
    fn unknown_tokens_stay_literal() {
        let data = sample_template_data();
        assert_eq!(render_custom("{{unknown}}", &data), "{{unknown}}");
    }

    #[test]
    fn writes_info_files() {
        let dir = crate::test_support::temp_dir("templates");
        let data = sample_template_data();
        let paths =
            write_info_files(&dir, "Balatro.Build.1.Linux64.public", &data, true, None).unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("[CS.RIN.RU Info]"));
        assert!(paths[1]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("[Upload Crew Info]"));
    }

    #[test]
    fn formats_utc_datetimes() {
        use chrono::TimeZone;
        let when = Utc.with_ymd_and_hms(2026, 11, 13, 9, 5, 3).unwrap();
        assert_eq!(
            format_utc_datetime(when),
            "November 13, 2026 - 09:05:03 UTC"
        );
    }

    #[test]
    fn converts_steam_bbcode_to_phpbb() {
        let input = "[h1]Major Update[/h1]\r\n[h2]Fixes[/h2]\n[p]Fixed [v1.2.3] crash.[/p]\n[list]\n[*]One[/*]\n[*]Two[/*]\n[/list]\n[olist][*]First[/*][/olist]\n[strike]Old[/strike]\n[img]{STEAM_CLAN_IMAGE}/123/pic.png[/img]\n[previewyoutube=dQw4w9WgXcQ;full][/previewyoutube]\n[dynamiclink href=\"https://example.com/notes\"][/dynamiclink]";
        let converted = steam_bbcode_to_phpbb(input);
        assert!(converted.contains("[size=140][b]Major Update[/b][/size]"));
        assert!(converted.contains("[size=120][b]Fixes[/b][/size]"));
        assert!(converted.contains("Fixed [v1.2.3] crash."));
        assert!(converted.contains("[*]One"));
        assert!(!converted.contains("[/*]"));
        assert!(converted.contains("[list=1][*]First[/list]"));
        assert!(converted.contains("[s]Old[/s]"));
        assert!(
            converted.contains("[img]https://clan.fastly.steamstatic.com/images/123/pic.png[/img]")
        );
        assert!(converted.contains("[url]https://www.youtube.com/watch?v=dQw4w9WgXcQ[/url]"));
        assert!(converted.contains("[url]https://example.com/notes[/url]"));
    }

    #[test]
    fn renders_patch_notes_spoiler_and_custom_token() {
        use chrono::TimeZone;
        let notes = PatchNotes {
            title: "Patch 1.1".into(),
            url: "https://store.steampowered.com/news/app/2379780/view/42".into(),
            date: Some(Utc.with_ymd_and_hms(2026, 12, 29, 12, 0, 0).unwrap()),
            contents: "[h2]Changes[/h2][list][*]Faster loading[/*][/list]".into(),
        };
        let formatted = format_patch_notes(&notes);
        let data = TemplateData {
            patch_notes: Some(formatted.clone()),
            ..sample_template_data()
        };

        let rin = render_builtin_rin(&data);
        assert!(rin.contains("[spoiler=\"[color=white]Patch Notes[/color]\"]"));
        assert!(rin.contains("[b]Patch 1.1[/b] [i](December 29, 2026 - 12:00:00 UTC)[/i]"));
        assert!(rin.contains("[url]https://store.steampowered.com/news/app/2379780/view/42[/url]"));
        assert!(rin.contains("[size=120][b]Changes[/b][/size]"));
        assert!(rin.contains("[*]Faster loading"));

        let crew = render_builtin_crew(&data);
        assert!(crew.contains("[spoiler=\"[color=white]Patch Notes[/color]\"]"));

        let custom = render_custom("Notes:\n{{patch_notes}}", &data);
        assert_eq!(custom, format!("Notes:\n{formatted}"));
    }
}
