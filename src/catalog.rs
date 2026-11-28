use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use ureq::Agent;

pub const OFFICIAL_CATALOG_URL: &str = "https://getartcraft.com/launcher-catalog.toml";
pub const STORYTOLD_REPOS_URL: &str =
    "https://api.github.com/orgs/storytold/repos?per_page=100&type=sources&sort=pushed";
pub const USER_AGENT: &str = concat!("CraftBackup/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CraftApp {
    pub id: String,
    pub name: String,
    pub repo: String,
    pub tagline: String,
    pub default_branch: String,
    pub latest_release: Option<String>,
    pub color: [u8; 3],
}

impl CraftApp {
    pub fn github_url(&self) -> String {
        format!("https://github.com/{}", self.repo)
    }

    pub fn clone_url(&self) -> String {
        format!("https://github.com/{}.git", self.repo)
    }

    pub fn archive_zip_url(&self, tag: Option<&str>) -> String {
        match tag {
            Some(t) => format!(
                "https://github.com/{}/archive/refs/tags/{}.zip",
                self.repo,
                percent_encode_path_segment(t)
            ),
            None => format!(
                "https://github.com/{}/archive/refs/heads/{}.zip",
                self.repo,
                percent_encode_path_segment(&self.default_branch)
            ),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CatalogLoadResult {
    pub apps: Vec<CraftApp>,
    pub source_note: String,
}

pub fn tls_config() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build()
}

pub fn http_agent() -> Agent {
    Agent::config_builder()
        .tls_config(tls_config())
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent(USER_AGENT)
        .build()
        .into()
}

pub fn http_no_redirect_agent() -> Agent {
    Agent::config_builder()
        .tls_config(tls_config())
        .timeout_global(Some(Duration::from_secs(12)))
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent(USER_AGENT)
        .build()
        .into()
}

/// Fetches the live list of official ArtCraft apps on GitHub (`github.com/storytold`).
///
/// Strategy:
/// 1. Read ArtCraft's official `launcher-catalog.toml` (`kind == "official"` + `launcher`).
///    This provides canonical names, brand colors, taglines, and latest release tags without
///    consuming GitHub API rate limit.
/// 2. Ensure ArtCraft's flagship `storytold/artcraft` repository is included and resolve its
///    latest release tag.
/// 3. Query `github.com/orgs/storytold/repos` to pick up accurate default branches and any
///    newly released ArtCraft apps not yet added to `launcher-catalog.toml`.
/// 4. Fall back cleanly to the built-in snapshot if offline.
pub fn fetch_artcraft_apps() -> CatalogLoadResult {
    let agent = http_agent();
    let no_redir = http_no_redirect_agent();

    let mut apps: Vec<CraftApp> = Vec::new();
    let mut from_catalog = false;
    let mut from_github = false;

    if let Ok(mut resp) = agent.get(OFFICIAL_CATALOG_URL).call() {
        if let Ok(text) = resp.body_mut().read_to_string() {
            if let Ok(parsed) = parse_launcher_catalog(&text) {
                apps = parsed;
                from_catalog = !apps.is_empty();
            }
        }
    }

    if apps.is_empty() {
        apps = builtin_apps();
    }

    // Ensure flagship storytold/artcraft is present.
    if !apps
        .iter()
        .any(|a| a.repo.eq_ignore_ascii_case("storytold/artcraft"))
    {
        apps.insert(
            0,
            CraftApp {
                id: "artcraft".into(),
                name: "ArtCraft".into(),
                repo: "storytold/artcraft".into(),
                tagline: "Intentional crafting engine for artists, designers, and filmmakers"
                    .into(),
                default_branch: "main".into(),
                latest_release: None,
                color: [129, 140, 248],
            },
        );
    }

    // Query GitHub org repos for default_branch accuracy and any new official ArtCraft apps.
    if let Ok(gh_repos) = fetch_storytold_repos(&agent) {
        from_github = true;
        merge_github_repos(&mut apps, &gh_repos, &no_redir);
    }

    // Resolve latest release for any app that didn't already get one from launcher-catalog.toml
    // (such as storytold/artcraft or newly discovered repos). Uses redirect lookup (no rate limit).
    for app in &mut apps {
        if app.latest_release.is_none() {
            app.latest_release = resolve_latest_release(&no_redir, &agent, &app.repo);
        }
    }

    let source_note = match (from_catalog, from_github) {
        (true, true) => "Live from ArtCraft catalog & GitHub".to_string(),
        (true, false) => "Live from ArtCraft catalog".to_string(),
        (false, true) => "Live from GitHub (storytold)".to_string(),
        (false, false) => "Offline fallback list (could not reach GitHub)".to_string(),
    };

    CatalogLoadResult { apps, source_note }
}

/// Resolves the latest stable GitHub release tag for `owner/repo`.
///
/// Prefers the `https://github.com/<repo>/releases/latest` HTTP redirect (no API rate limit),
/// and falls back to the GitHub REST API if needed.
pub fn resolve_latest_release(
    no_redir: &Agent,
    api_agent: &Agent,
    repo: &str,
) -> Option<String> {
    let latest_url = format!("https://github.com/{repo}/releases/latest");
    if let Ok(resp) = no_redir.get(&latest_url).call() {
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
                if let Some(tag) = extract_tag_from_location(loc) {
                    return Some(tag);
                }
            }
            // Redirected to `/releases` without `/tag/` means no published releases.
            return None;
        }
    }

    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    if let Ok(mut resp) = api_agent
        .get(&api_url)
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        if let Ok(val) = resp.body_mut().read_json::<GhRelease>() {
            if !val.tag_name.is_empty() {
                return Some(val.tag_name);
            }
        }
    }

    None
}

fn extract_tag_from_location(location: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let idx = location.find(marker)?;
    let raw = &location[idx + marker.len()..];
    let tag = raw.split(['?', '#']).next().unwrap_or(raw).trim();
    if tag.is_empty() {
        None
    } else {
        Some(percent_decode(tag))
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
}

#[derive(Deserialize)]
struct CatalogDoc {
    launcher: Option<CatalogLauncher>,
    #[serde(default)]
    apps: Vec<CatalogApp>,
}

#[derive(Deserialize)]
struct CatalogLauncher {
    id: String,
    name: String,
    repo: String,
    releases: Option<CatalogReleases>,
}

#[derive(Deserialize)]
struct CatalogApp {
    id: String,
    name: String,
    repo: String,
    #[serde(default)]
    tagline: String,
    #[serde(default)]
    kind: String,
    #[serde(default = "default_color")]
    color: [u8; 3],
    releases: Option<CatalogReleases>,
}

#[derive(Deserialize)]
struct CatalogReleases {
    stable: Option<CatalogReleaseEntry>,
    prerelease: Option<CatalogReleaseEntry>,
}

#[derive(Deserialize)]
struct CatalogReleaseEntry {
    tag: String,
}

fn default_color() -> [u8; 3] {
    [99, 102, 241]
}

fn pick_catalog_tag(releases: Option<CatalogReleases>) -> Option<String> {
    let r = releases?;
    r.stable
        .map(|s| s.tag)
        .or_else(|| r.prerelease.map(|p| p.tag))
        .filter(|t| !t.trim().is_empty())
}

pub fn parse_launcher_catalog(toml_text: &str) -> Result<Vec<CraftApp>, toml::de::Error> {
    let doc: CatalogDoc = toml::from_str(toml_text)?;
    let mut apps = Vec::new();
    let mut seen = HashSet::new();

    for entry in doc.apps {
        let is_official = entry.kind.eq_ignore_ascii_case("official")
            || entry.repo.to_ascii_lowercase().starts_with("storytold/");
        if !is_official {
            continue;
        }
        let repo_key = entry.repo.to_ascii_lowercase();
        if !seen.insert(repo_key) {
            continue;
        }
        apps.push(CraftApp {
            id: entry.id,
            name: entry.name,
            repo: entry.repo,
            tagline: entry.tagline,
            default_branch: "main".into(),
            latest_release: pick_catalog_tag(entry.releases),
            color: entry.color,
        });
    }

    if let Some(launcher) = doc.launcher {
        let repo_key = launcher.repo.to_ascii_lowercase();
        if launcher.repo.to_ascii_lowercase().starts_with("storytold/") && seen.insert(repo_key) {
            apps.push(CraftApp {
                id: launcher.id,
                name: launcher.name,
                repo: launcher.repo,
                tagline: "The Craft App Launcher".into(),
                default_branch: "main".into(),
                latest_release: pick_catalog_tag(launcher.releases),
                color: [148, 163, 184],
            });
        }
    }

    Ok(apps)
}

#[derive(Deserialize, Clone, Debug)]
pub struct GhRepo {
    pub name: String,
    pub full_name: String,
    pub description: Option<String>,
    pub default_branch: Option<String>,
    #[serde(default)]
    pub fork: bool,
    #[serde(default)]
    pub archived: bool,
}

fn fetch_storytold_repos(agent: &Agent) -> Result<Vec<GhRepo>, String> {
    let mut resp = agent
        .get(STORYTOLD_REPOS_URL)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| e.to_string())?;
    resp.body_mut()
        .read_json::<Vec<GhRepo>>()
        .map_err(|e| e.to_string())
}

const NON_APP_REPOS: &[&str] = &[
    ".github",
    "artcraft-services",
    "artcraftx",
    "autocraft",
    "craft-ai-integrations",
    "craft-arc-runner",
    "craft-common-actions",
    "craft-contrib",
    "craft-extensions",
    "craft-fonts",
    "craft-i18n",
    "craft-launcher-assets",
    "craft-libs",
    "craft-pr-review-tool",
    "craft-repo-status-app",
    "craft-skills",
    "craft-wiki",
    "crafthub",
    "placeholder-artcraft",
    "tokencraft",
];

fn is_candidate_new_app(repo: &GhRepo) -> bool {
    if repo.fork || repo.archived {
        return false;
    }
    let lower = repo.name.to_ascii_lowercase();
    if lower.ends_with("-corpus") || NON_APP_REPOS.contains(&lower.as_str()) {
        return false;
    }
    lower.ends_with("craft") || lower.starts_with("craft-")
}

fn merge_github_repos(apps: &mut Vec<CraftApp>, gh_repos: &[GhRepo], no_redir: &Agent) {
    let mut by_repo: HashMap<String, usize> = HashMap::new();
    for (idx, app) in apps.iter().enumerate() {
        by_repo.insert(app.repo.to_ascii_lowercase(), idx);
    }

    for r in gh_repos {
        let key = r.full_name.to_ascii_lowercase();
        if let Some(&idx) = by_repo.get(&key) {
            if let Some(branch) = &r.default_branch {
                if !branch.is_empty() {
                    apps[idx].default_branch = branch.clone();
                }
            }
            if apps[idx].tagline.is_empty() {
                if let Some(desc) = &r.description {
                    apps[idx].tagline = clean_tagline(&apps[idx].name, desc);
                }
            }
            continue;
        }

        if !is_candidate_new_app(r) {
            continue;
        }

        // Only auto-add a newly discovered repo if it has a published GitHub release,
        // avoiding work-in-progress scaffolding or helper repos.
        let latest_url = format!("https://github.com/{}/releases/latest", r.full_name);
        let latest_tag = no_redir.get(&latest_url).call().ok().and_then(|resp| {
            let status = resp.status().as_u16();
            if (300..400).contains(&status) {
                resp.headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .and_then(extract_tag_from_location)
            } else {
                None
            }
        });

        if let Some(tag) = latest_tag {
            let name = infer_display_name(&r.name, r.description.as_deref());
            let tagline = r
                .description
                .as_deref()
                .map(|d| clean_tagline(&name, d))
                .unwrap_or_default();
            by_repo.insert(key, apps.len());
            apps.push(CraftApp {
                id: r.name.to_ascii_lowercase(),
                name,
                repo: r.full_name.clone(),
                tagline,
                default_branch: r
                    .default_branch
                    .clone()
                    .unwrap_or_else(|| "main".into()),
                latest_release: Some(tag),
                color: [99, 102, 241],
            });
        }
    }
}

fn infer_display_name(repo_name: &str, description: Option<&str>) -> String {
    if let Some(desc) = description {
        if let Some((prefix, _)) = desc.split_once(':') {
            let p = prefix.trim();
            if !p.is_empty() && p.len() <= 32 {
                return p.to_string();
            }
        }
    }
    let lower = repo_name.to_ascii_lowercase();
    if let Some(stem) = lower.strip_suffix("craft") {
        if !stem.is_empty() && !stem.contains('-') {
            let mut chars = stem.chars();
            if let Some(first) = chars.next() {
                return format!("{}{}Craft", first.to_ascii_uppercase(), chars.as_str());
            }
        }
    }
    repo_name
        .split('-')
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut c = part.chars();
            match c.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), c.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean_tagline(name: &str, description: &str) -> String {
    let trimmed = description.trim();
    let prefix = format!("{name}:");
    if trimmed.len() > prefix.len()
        && trimmed[..prefix.len()].eq_ignore_ascii_case(&prefix)
    {
        trimmed[prefix.len()..].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn builtin_apps() -> Vec<CraftApp> {
    let entries: &[(&str, &str, &str, &str, [u8; 3])] = &[
        (
            "artcraft",
            "ArtCraft",
            "storytold/artcraft",
            "Intentional crafting engine for artists, designers, and filmmakers",
            [129, 140, 248],
        ),
        (
            "photocraft",
            "PhotoCraft",
            "storytold/photocraft",
            "Image editing",
            [59, 130, 246],
        ),
        (
            "vectorcraft",
            "VectorCraft",
            "storytold/vectorcraft",
            "Vector illustration",
            [249, 115, 22],
        ),
        (
            "filmcraft",
            "FilmCraft",
            "storytold/filmcraft",
            "Video editing, color and sound",
            [168, 85, 247],
        ),
        (
            "lightcraft",
            "LightCraft",
            "storytold/lightcraft",
            "Photo library and raw development",
            [14, 165, 233],
        ),
        (
            "pdfcraft",
            "PdfCraft",
            "storytold/pdfcraft",
            "Reading, organizing and protecting PDFs",
            [239, 68, 68],
        ),
        (
            "effectcraft",
            "EffectCraft",
            "storytold/effectcraft",
            "Motion graphics and visual effects",
            [139, 92, 246],
        ),
        (
            "anicraft",
            "AniCraft",
            "storytold/anicraft",
            "2D vector animation",
            [236, 72, 153],
        ),
        (
            "designcraft",
            "DesignCraft",
            "storytold/designcraft",
            "Page layout and publishing",
            [244, 63, 94],
        ),
        (
            "figcraft",
            "FigCraft",
            "storytold/figcraft",
            "Interface design and prototyping",
            [16, 185, 129],
        ),
        (
            "wordcraft",
            "WordCraft",
            "storytold/wordcraft",
            "Writing and document design",
            [37, 99, 235],
        ),
        (
            "soundcraft",
            "SoundCraft",
            "storytold/soundcraft",
            "Recording, editing and mixing audio",
            [20, 184, 166],
        ),
        (
            "deckcraft",
            "DeckCraft",
            "storytold/deckcraft",
            "Presentations and slide shows",
            [245, 158, 11],
        ),
        (
            "cadcraft",
            "CADCraft",
            "storytold/cadcraft",
            "Computer-aided design and drafting",
            [6, 182, 212],
        ),
        (
            "gridcraft",
            "GridCraft",
            "storytold/gridcraft",
            "Spreadsheets and data",
            [34, 197, 94],
        ),
        (
            "texturecraft",
            "TextureCraft",
            "storytold/texturecraft",
            "3D texture painting",
            [217, 70, 239],
        ),
        (
            "materialcraft",
            "MaterialCraft",
            "storytold/materialcraft",
            "Procedural material design",
            [234, 88, 12],
        ),
        (
            "craft-anything",
            "Craft Anything",
            "storytold/craft-anything",
            "Find out how any software works, then craft your own",
            [99, 102, 241],
        ),
        (
            "artcraft-launcher",
            "ArtCraft Launcher",
            "storytold/craft-launcher",
            "The Craft App Launcher",
            [148, 163, 184],
        ),
    ];

    entries
        .iter()
        .map(|(id, name, repo, tagline, color)| CraftApp {
            id: (*id).into(),
            name: (*name).into(),
            repo: (*repo).into(),
            tagline: (*tagline).into(),
            default_branch: "main".into(),
            latest_release: None,
            color: *color,
        })
        .collect()
}

fn percent_encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_official_apps_and_skips_community_apps() {
        let sample = r#"
[launcher]
id = "artcraft-launcher"
name = "ArtCraft Launcher"
repo = "storytold/craft-launcher"
[launcher.releases.stable]
tag = "v0.20.3"

[[apps]]
id = "photocraft"
name = "PhotoCraft"
repo = "storytold/photocraft"
tagline = "Image editing"
kind = "official"
color = [10, 20, 30]
[apps.releases.stable]
tag = "v0.23.1"

[[apps]]
id = "solidcraft"
name = "SolidCraft"
repo = "tangency-labs/solidcraft"
tagline = "Parametric 3D CAD"
kind = "community"
color = [1, 2, 3]
[apps.releases.stable]
tag = "v0.51.2"
"#;

        let apps = parse_launcher_catalog(sample).unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].name, "PhotoCraft");
        assert_eq!(apps[0].latest_release.as_deref(), Some("v0.23.1"));
        assert_eq!(apps[1].name, "ArtCraft Launcher");
        assert_eq!(apps[1].latest_release.as_deref(), Some("v0.20.3"));
    }

    #[test]
    fn extracts_tag_from_github_redirect_location() {
        assert_eq!(
            extract_tag_from_location(
                "https://github.com/storytold/artcraft/releases/tag/artcraft-v0.41.1"
            )
            .as_deref(),
            Some("artcraft-v0.41.1")
        );
        assert_eq!(
            extract_tag_from_location("https://github.com/storytold/tokencraft/releases"),
            None
        );
    }

    #[test]
    fn infers_display_name_cleanly() {
        assert_eq!(
            infer_display_name("musiccraft", Some("MusicCraft: Open-source DAW")),
            "MusicCraft"
        );
        assert_eq!(infer_display_name("codecraft", None), "CodeCraft");
    }
}
