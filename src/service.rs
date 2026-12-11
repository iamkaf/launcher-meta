use crate::config::*;
use crate::types::*;
use crate::util::unique_preserving_order;
use crate::versioning::*;
use futures_util::future::join_all;
use serde::Deserialize;
use std::collections::BTreeMap;

#[cfg(target_arch = "wasm32")]
use worker::{AbortSignal, Fetch, Headers, Method, Request, RequestInit};

#[derive(Clone, Debug, Default)]
pub struct UpstreamConfig {
    pub modrinth_token: Option<String>,
}

#[cfg(target_arch = "wasm32")]
async fn fetch_text(url: &str, config: &UpstreamConfig) -> Result<String, String> {
    let headers = Headers::new();
    headers
        .set("User-Agent", USER_AGENT)
        .map_err(|error| error.to_string())?;
    headers
        .set(
            "Accept",
            "application/json, text/xml, application/xml, text/plain;q=0.8",
        )
        .map_err(|error| error.to_string())?;
    if url.starts_with("https://api.modrinth.com/") {
        if let Some(token) = config.modrinth_token.as_deref() {
            headers
                .set("Authorization", &format!("Bearer {token}"))
                .map_err(|error| error.to_string())?;
        }
    }

    let mut init = RequestInit::new();
    init.with_method(Method::Get);
    init.with_headers(headers);

    let request = Request::new_with_init(url, &init).map_err(|error| error.to_string())?;
    let signal = AbortSignal::from(web_sys::AbortSignal::timeout_with_u32(UPSTREAM_TIMEOUT_MS));
    let mut response = Fetch::Request(request)
        .send_with_signal(&signal)
        .await
        .map_err(|error| error.to_string())?;

    if !(200..=299).contains(&response.status_code()) {
        return Err(format!("upstream returned HTTP {}", response.status_code()));
    }

    response.text().await.map_err(|error| error.to_string())
}

#[cfg(target_arch = "wasm32")]
pub async fn fetch_health(url: &str, config: &UpstreamConfig) -> String {
    match fetch_text(url, config).await {
        Ok(_) => "ok".to_string(),
        Err(_) => "error".to_string(),
    }
}

#[cfg(target_arch = "wasm32")]
pub async fn minecraft_versions(config: &UpstreamConfig) -> Result<VersionsData, String> {
    #[derive(Deserialize)]
    struct Manifest {
        versions: Vec<ManifestVersion>,
    }

    #[derive(Deserialize)]
    struct ManifestVersion {
        id: String,
        #[serde(rename = "type")]
        kind: String,
    }

    let body = fetch_text(MOJANG_MANIFEST_URL, config).await?;
    let manifest: Manifest = serde_json::from_str(&body).map_err(|error| error.to_string())?;
    Ok(VersionsData {
        versions: manifest
            .versions
            .into_iter()
            .map(|version| MinecraftVersion {
                id: version.id,
                kind: version.kind,
            })
            .collect(),
    })
}

#[cfg(target_arch = "wasm32")]
pub async fn loaders_for_minecraft(minecraft: &str, config: &UpstreamConfig) -> LoadersData {
    let (fabric, forge, neoforge) = futures_util::join!(
        resolve_fabric_loader(minecraft, config),
        resolve_forge_loader(minecraft, config),
        resolve_neoforge_loader(minecraft, config)
    );

    LoadersData {
        minecraft: minecraft.to_string(),
        loaders: vec![fabric, forge, neoforge],
    }
}

#[cfg(target_arch = "wasm32")]
async fn resolve_fabric_loader(minecraft: &str, config: &UpstreamConfig) -> LoaderItem {
    let url = format!("{FABRIC_LOADER_BASE_URL}/{minecraft}");
    match fetch_text(&url, config)
        .await
        .and_then(|body| parse_fabric_metadata(&body))
    {
        Ok(metadata) => LoaderItem {
            loader: "fabric".to_string(),
            status: ItemStatus::Ok,
            version: metadata.loader.version,
            maven: Some(metadata.loader.maven),
            source: url,
            error: None,
        },
        Err(error) if is_upstream_404(&error) => loader_unavailable("fabric", &url),
        Err(error) => loader_error("fabric", &url, error),
    }
}

fn is_upstream_404(error: &str) -> bool {
    error == "upstream returned HTTP 404"
}

#[cfg(target_arch = "wasm32")]
async fn resolve_forge_loader(minecraft: &str, config: &UpstreamConfig) -> LoaderItem {
    match fetch_text(FORGE_METADATA_URL, config).await {
        Ok(body) => match latest_forge_version(&body, minecraft) {
            Some(version) => {
                let artifact = installer_artifact_version("forge", minecraft, &version);
                LoaderItem {
                    loader: "forge".to_string(),
                    status: ItemStatus::Ok,
                    version: Some(artifact.clone()),
                    maven: Some(format!("net.minecraftforge:forge:{artifact}:installer")),
                    source: FORGE_METADATA_URL.to_string(),
                    error: None,
                }
            }
            None => loader_unavailable("forge", FORGE_METADATA_URL),
        },
        Err(error) => loader_error("forge", FORGE_METADATA_URL, error),
    }
}

#[cfg(target_arch = "wasm32")]
async fn resolve_neoforge_loader(minecraft: &str, config: &UpstreamConfig) -> LoaderItem {
    let source = neoforge_source(minecraft);
    let url = if source.legacy_1201 {
        NEOFORGE_LEGACY_METADATA_URL
    } else {
        NEOFORGE_METADATA_URL
    };

    match fetch_text(url, config).await {
        Ok(body) => match latest_neoforge_version(&body, source, minecraft) {
            Some(version) => {
                let group_artifact = if source.artifact_kind == "neoforge-legacy" {
                    "net.neoforged:forge"
                } else {
                    "net.neoforged:neoforge"
                };
                LoaderItem {
                    loader: "neoforge".to_string(),
                    status: ItemStatus::Ok,
                    version: Some(version.clone()),
                    maven: Some(format!("{group_artifact}:{version}:installer")),
                    source: url.to_string(),
                    error: None,
                }
            }
            None => loader_unavailable("neoforge", url),
        },
        Err(error) => loader_error("neoforge", url, error),
    }
}

fn loader_error(loader: &str, source: &str, error: String) -> LoaderItem {
    LoaderItem {
        loader: loader.to_string(),
        status: ItemStatus::Error,
        version: None,
        maven: None,
        source: source.to_string(),
        error: Some(error),
    }
}

fn loader_unavailable(loader: &str, source: &str) -> LoaderItem {
    LoaderItem {
        loader: loader.to_string(),
        status: ItemStatus::Unavailable,
        version: None,
        maven: None,
        source: source.to_string(),
        error: None,
    }
}

#[cfg(target_arch = "wasm32")]
pub async fn dependencies_for_minecraft(
    minecraft: &str,
    mods: &[String],
    config: &UpstreamConfig,
) -> DependenciesData {
    let mut ids: Vec<String> = BUILT_INS.iter().map(|id| id.to_string()).collect();
    ids.extend(mods.iter().cloned());
    ids = unique_preserving_order(ids);

    let futures = ids
        .iter()
        .map(|id| dependency_for_minecraft(id, minecraft, config));
    let dependencies = join_all(futures).await;
    DependenciesData {
        minecraft: minecraft.to_string(),
        dependencies,
    }
}

#[cfg(target_arch = "wasm32")]
async fn dependency_for_minecraft(
    id: &str,
    minecraft: &str,
    config: &UpstreamConfig,
) -> DependencyItem {
    match id {
        "forge" => {
            loader_dependency_with_changelog(
                "forge",
                resolve_forge_loader(minecraft, config).await,
                config,
            )
            .await
        }
        "neoforge" => {
            loader_dependency_with_changelog(
                "neoforge",
                resolve_neoforge_loader(minecraft, config).await,
                config,
            )
            .await
        }
        "fabric-loader" => loader_dependency(
            "fabric-loader",
            "loader",
            resolve_fabric_loader(minecraft, config).await,
        ),
        "parchment" => resolve_parchment(minecraft, config).await,
        "neoform" => {
            resolve_prefixed_maven(
                "neoform",
                "mapping",
                NEOFORM_METADATA_URL,
                &format!("{minecraft}-"),
                "https://maven.neoforged.net/releases/net/neoforged/neoform/",
                None,
                config,
            )
            .await
        }
        "forgegradle" => {
            resolve_latest_maven(
                "forgegradle",
                "tool",
                FORGEGRADLE_METADATA_URL,
                "https://plugins.gradle.org/plugin/net.minecraftforge.gradle",
                config,
            )
            .await
        }
        "moddev-gradle" => {
            resolve_latest_maven(
                "moddev-gradle",
                "tool",
                MODDEV_GRADLE_METADATA_URL,
                "https://maven.neoforged.net/releases/net/neoforged/moddev-gradle/",
                config,
            )
            .await
        }
        "loom" => resolve_loom(minecraft, config).await,
        "stonecutter" => {
            resolve_latest_maven(
                "stonecutter",
                "tool",
                STONECUTTER_METADATA_URL,
                "https://plugins.gradle.org/plugin/dev.kikugie.stonecutter",
                config,
            )
            .await
        }
        project => resolve_modrinth_project(project, minecraft, config).await,
    }
}

fn loader_dependency(id: &str, kind: &str, loader: LoaderItem) -> DependencyItem {
    let mut loader_versions = LoaderVersions::default();
    match loader.loader.as_str() {
        "forge" => loader_versions.forge = loader.version.clone(),
        "neoforge" => loader_versions.neoforge = loader.version.clone(),
        "fabric" => loader_versions.fabric = loader.version.clone(),
        _ => {}
    }

    DependencyItem {
        id: id.to_string(),
        kind: kind.to_string(),
        status: loader.status,
        version: loader.version,
        loader_versions,
        coordinates: loader.maven,
        source: loader.source,
        changelog: None,
        error: loader.error,
    }
}

#[cfg(target_arch = "wasm32")]
async fn loader_dependency_with_changelog(
    id: &str,
    loader: LoaderItem,
    config: &UpstreamConfig,
) -> DependencyItem {
    let mut dependency = loader_dependency(id, "loader", loader);
    let Some(version) = dependency.version.as_deref() else {
        return dependency;
    };

    let (url, entry_version) = match id {
        "forge" => {
            let entry_version = version
                .split_once('-')
                .map(|(_, forge_version)| forge_version)
                .unwrap_or(version);
            (
                format!(
                    "https://maven.minecraftforge.net/net/minecraftforge/forge/{version}/forge-{version}-changelog.txt"
                ),
                entry_version,
            )
        }
        "neoforge" => {
            let artifact = if dependency
                .coordinates
                .as_deref()
                .is_some_and(|coordinates| coordinates.starts_with("net.neoforged:forge:"))
            {
                "forge"
            } else {
                "neoforge"
            };
            let entry_version = if artifact == "forge" {
                version
                    .split_once('-')
                    .map(|(_, forge_version)| forge_version)
                    .unwrap_or(version)
            } else {
                version
            };
            (
                format!(
                    "https://maven.neoforged.net/releases/net/neoforged/{artifact}/{version}/{artifact}-{version}-changelog.txt"
                ),
                entry_version,
            )
        }
        _ => return dependency,
    };

    dependency.changelog = fetch_text(&url, config)
        .await
        .ok()
        .and_then(|body| changelog_entry(&body, entry_version));
    dependency
}

pub fn changelog_entry(changelog: &str, version: &str) -> Option<String> {
    let plain_marker = format!("- {version}");
    let code_marker = format!("- `{version}`");
    let mut lines = changelog.lines();

    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        let rest = [plain_marker.as_str(), code_marker.as_str()]
            .into_iter()
            .find_map(|marker| {
                trimmed
                    .strip_prefix(marker)
                    .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
            });
        let Some(rest) = rest else {
            continue;
        };

        let mut entry = vec![rest.trim().to_string()];
        for continuation in lines {
            let continuation = continuation.trim();
            if continuation.starts_with("- ") {
                break;
            }
            if continuation.is_empty() || continuation.starts_with("Co-authored-by:") {
                continue;
            }
            entry.push(continuation.to_string());
        }
        let entry = entry.join("\n").trim().to_string();
        return (!entry.is_empty()).then_some(entry);
    }

    None
}

#[cfg(target_arch = "wasm32")]
async fn resolve_parchment(minecraft: &str, config: &UpstreamConfig) -> DependencyItem {
    if is_unobfuscated_minecraft(minecraft) {
        return DependencyItem {
            id: "parchment".to_string(),
            kind: "mapping".to_string(),
            status: ItemStatus::Unavailable,
            version: None,
            loader_versions: LoaderVersions::default(),
            coordinates: None,
            source: "https://maven.parchmentmc.org/".to_string(),
            changelog: None,
            error: None,
        };
    }

    let candidates = parchment_candidates(minecraft);
    for candidate in candidates {
        let url = PARCHMENT_BASE_URL.replace("{version}", &candidate);
        let Ok(body) = fetch_text(&url, config).await else {
            continue;
        };
        let versions: Vec<String> = maven_metadata_versions(&body)
            .into_iter()
            .filter(|version| !version.contains("nightly") && !version.contains("SNAPSHOT"))
            .collect();
        let Some(version) = sort_semverish(versions).pop() else {
            continue;
        };
        return DependencyItem {
            id: "parchment".to_string(),
            kind: "mapping".to_string(),
            status: ItemStatus::Ok,
            version: Some(version),
            loader_versions: LoaderVersions::default(),
            coordinates: None,
            source: url,
            changelog: None,
            error: None,
        };
    }
    dependency_error(
        "parchment",
        "mapping",
        "https://maven.parchmentmc.org/",
        "no Parchment version found",
    )
}

fn parchment_candidates(minecraft: &str) -> Vec<String> {
    let mut candidates = vec![minecraft.to_string()];
    let parts: Vec<&str> = minecraft.split('.').collect();
    if parts.len() >= 3 {
        let major = parts[0];
        let minor = parts[1];
        let patch = parts[2]
            .split('-')
            .next()
            .and_then(|value| value.parse::<i32>().ok())
            .unwrap_or(0);
        for patch in (0..patch).rev() {
            candidates.push(format!("{major}.{minor}.{patch}"));
        }
    }
    candidates
}

fn is_unobfuscated_minecraft(minecraft: &str) -> bool {
    let core = minecraft.split('-').next().unwrap_or(minecraft);
    let mut parts = core.split('.');
    let Some(major) = parts.next().and_then(|value| value.parse::<u32>().ok()) else {
        return false;
    };
    let Some(minor) = parts.next().and_then(|value| value.parse::<u32>().ok()) else {
        return false;
    };

    major > 26 || (major == 26 && minor >= 1)
}

#[cfg(target_arch = "wasm32")]
async fn resolve_prefixed_maven(
    id: &str,
    kind: &str,
    metadata_url: &str,
    prefix: &str,
    source: &str,
    coordinates_group: Option<&str>,
    config: &UpstreamConfig,
) -> DependencyItem {
    match fetch_text(metadata_url, config).await {
        Ok(body) => {
            let versions: Vec<String> = maven_metadata_versions(&body)
                .into_iter()
                .filter(|version| version.starts_with(prefix))
                .collect();
            match sort_semverish(versions).pop() {
                Some(version) => DependencyItem {
                    id: id.to_string(),
                    kind: kind.to_string(),
                    status: ItemStatus::Ok,
                    coordinates: coordinates_group.map(|group| format!("{group}:{version}")),
                    version: Some(version),
                    loader_versions: LoaderVersions::default(),
                    source: source.to_string(),
                    changelog: None,
                    error: None,
                },
                None => dependency_error(id, kind, source, "no matching Maven version found"),
            }
        }
        Err(error) => dependency_error(id, kind, source, error),
    }
}

#[cfg(target_arch = "wasm32")]
async fn resolve_latest_maven(
    id: &str,
    kind: &str,
    metadata_url: &str,
    source: &str,
    config: &UpstreamConfig,
) -> DependencyItem {
    match fetch_text(metadata_url, config).await {
        Ok(body) => match latest_maven_version(&body) {
            Some(version) => DependencyItem {
                id: id.to_string(),
                kind: kind.to_string(),
                status: ItemStatus::Ok,
                version: Some(version),
                loader_versions: LoaderVersions::default(),
                coordinates: None,
                source: source.to_string(),
                changelog: None,
                error: None,
            },
            None => dependency_error(id, kind, source, "no Maven version found"),
        },
        Err(error) => dependency_error(id, kind, source, error),
    }
}

#[cfg(target_arch = "wasm32")]
async fn resolve_loom(_minecraft: &str, config: &UpstreamConfig) -> DependencyItem {
    match fetch_text(LOOM_METADATA_URL, config).await {
        Ok(body) => {
            let versions: Vec<String> = maven_metadata_versions(&body)
                .into_iter()
                .filter(|version| version.contains("SNAPSHOT"))
                .collect();
            match sort_semverish(versions).pop() {
                Some(version) => DependencyItem {
                    id: "loom".to_string(),
                    kind: "tool".to_string(),
                    status: ItemStatus::Ok,
                    version: Some(version.clone()),
                    loader_versions: LoaderVersions {
                        fabric: Some(version),
                        ..LoaderVersions::default()
                    },
                    coordinates: None,
                    source: "https://maven.fabricmc.net/net/fabricmc/fabric-loom/".to_string(),
                    changelog: None,
                    error: None,
                },
                None => dependency_error(
                    "loom",
                    "tool",
                    "https://maven.fabricmc.net/net/fabricmc/fabric-loom/",
                    "no Loom SNAPSHOT version found",
                ),
            }
        }
        Err(error) => dependency_error(
            "loom",
            "tool",
            "https://maven.fabricmc.net/net/fabricmc/fabric-loom/",
            error,
        ),
    }
}

#[derive(Debug, Deserialize)]
struct ModrinthProject {
    slug: String,
}

#[derive(Debug, Deserialize)]
struct ModrinthVersion {
    version_number: String,
    version_type: ModrinthVersionType,
    date_published: String,
    loaders: Vec<String>,
    changelog: Option<String>,
}

/// Ordered by preference: a release beats any beta, a beta beats any alpha.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
enum ModrinthVersionType {
    Alpha,
    Beta,
    Release,
}

/// The newest version of the most stable channel. Modrinth tags pre-release builds with the
/// release they precede (Fabric API's 26.4.1 beta also lists 26.4), so newest alone can pick a
/// beta over a release for the same Minecraft version.
fn preferred_modrinth_version<'a>(
    versions: impl Iterator<Item = &'a ModrinthVersion>,
) -> Option<&'a ModrinthVersion> {
    versions.max_by_key(|version| (version.version_type, &version.date_published))
}

#[cfg(target_arch = "wasm32")]
async fn resolve_modrinth_project(
    project: &str,
    minecraft: &str,
    config: &UpstreamConfig,
) -> DependencyItem {
    let encoded_versions = format!("%5B%22{minecraft}%22%5D");
    let versions_url =
        format!("{MODRINTH_PROJECT_BASE_URL}/{project}/version?game_versions={encoded_versions}");
    let project_url = format!("{MODRINTH_PROJECT_BASE_URL}/{project}");
    let source = format!("https://modrinth.com/mod/{project}");

    let (versions_body, project_body) = futures_util::join!(
        fetch_text(&versions_url, config),
        fetch_text(&project_url, config)
    );

    let versions_body = match versions_body {
        Ok(body) => body,
        Err(error) => return dependency_error(project, "mod", &source, error),
    };
    let versions: Vec<ModrinthVersion> = match serde_json::from_str(&versions_body) {
        Ok(versions) => versions,
        Err(error) => return dependency_error(project, "mod", &source, error.to_string()),
    };
    let Some(latest) = preferred_modrinth_version(versions.iter()) else {
        return dependency_unavailable(project, "mod", &source);
    };

    let mut loader_versions = LoaderVersions::default();
    for loader in ["forge", "neoforge", "fabric"] {
        if let Some(version) = preferred_modrinth_version(
            versions
                .iter()
                .filter(|version| version.loaders.iter().any(|candidate| candidate == loader)),
        ) {
            match loader {
                "forge" => loader_versions.forge = Some(version.version_number.clone()),
                "neoforge" => loader_versions.neoforge = Some(version.version_number.clone()),
                "fabric" => loader_versions.fabric = Some(version.version_number.clone()),
                _ => {}
            }
        }
    }

    let id = project_body
        .ok()
        .and_then(|body| serde_json::from_str::<ModrinthProject>(&body).ok())
        .map(|project| project.slug)
        .unwrap_or_else(|| project.to_string());

    DependencyItem {
        id,
        kind: "mod".to_string(),
        status: ItemStatus::Ok,
        version: Some(latest.version_number.clone()),
        loader_versions,
        coordinates: Some(format!(
            "maven.modrinth:{project}:{}",
            latest.version_number
        )),
        source,
        changelog: latest
            .changelog
            .as_deref()
            .map(str::trim)
            .filter(|changelog| !changelog.is_empty())
            .map(str::to_string),
        error: None,
    }
}

fn dependency_error(
    id: &str,
    kind: &str,
    source: &str,
    error: impl Into<String>,
) -> DependencyItem {
    DependencyItem {
        id: id.to_string(),
        kind: kind.to_string(),
        status: ItemStatus::Error,
        version: None,
        loader_versions: LoaderVersions::default(),
        coordinates: None,
        source: source.to_string(),
        changelog: None,
        error: Some(error.into()),
    }
}

fn dependency_unavailable(id: &str, kind: &str, source: &str) -> DependencyItem {
    DependencyItem {
        id: id.to_string(),
        kind: kind.to_string(),
        status: ItemStatus::Unavailable,
        version: None,
        loader_versions: LoaderVersions::default(),
        coordinates: None,
        source: source.to_string(),
        changelog: None,
        error: None,
    }
}

#[cfg(target_arch = "wasm32")]
pub async fn compatibility(
    mods: &[String],
    minecraft_versions: &[String],
    config: &UpstreamConfig,
) -> CompatibilityData {
    let mut out: BTreeMap<String, BTreeMap<String, LoaderVersions>> = BTreeMap::new();
    let futures = mods.iter().flat_map(|modrinth_mod| {
        minecraft_versions.iter().map(move |minecraft| async move {
            let item = dependency_for_minecraft(modrinth_mod, minecraft, config).await;
            (
                modrinth_mod.clone(),
                minecraft.clone(),
                item.loader_versions,
            )
        })
    });

    for (modrinth_mod, minecraft, loaders) in join_all(futures).await {
        out.entry(modrinth_mod)
            .or_default()
            .insert(minecraft, loaders);
    }

    CompatibilityData { mods: out }
}

#[cfg(test)]
pub fn compatibility_nulls(mods: &[String], minecraft_versions: &[String]) -> CompatibilityData {
    let mut out = BTreeMap::new();
    for modrinth_mod in mods {
        let mut versions = BTreeMap::new();
        for minecraft in minecraft_versions {
            versions.insert(minecraft.clone(), LoaderVersions::default());
        }
        out.insert(modrinth_mod.clone(), versions);
    }
    CompatibilityData { mods: out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modrinth_release_beats_newer_beta() {
        let versions: Vec<ModrinthVersion> = serde_json::from_str(
            r#"[
                {"version_number": "0.169.3+26.4.1", "version_type": "beta", "date_published": "2026-12-10T13:31:00Z", "loaders": ["fabric"], "changelog": null},
                {"version_number": "0.169.3+26.4", "version_type": "release", "date_published": "2026-12-09T13:07:00Z", "loaders": ["fabric"], "changelog": null},
                {"version_number": "0.169.2+26.4", "version_type": "release", "date_published": "2026-12-07T14:34:00Z", "loaders": ["fabric"], "changelog": null}
            ]"#,
        )
        .unwrap();
        let preferred = preferred_modrinth_version(versions.iter()).unwrap();
        assert_eq!(preferred.version_number, "0.169.3+26.4");
    }

    #[test]
    fn modrinth_newest_beta_when_no_release() {
        let versions: Vec<ModrinthVersion> = serde_json::from_str(
            r#"[
                {"version_number": "22.0.0-rc.1", "version_type": "beta", "date_published": "2026-12-09T00:00:00Z", "loaders": ["fabric"], "changelog": null},
                {"version_number": "22.0.0-beta.3", "version_type": "beta", "date_published": "2026-12-01T00:00:00Z", "loaders": ["fabric"], "changelog": null}
            ]"#,
        )
        .unwrap();
        let preferred = preferred_modrinth_version(versions.iter()).unwrap();
        assert_eq!(preferred.version_number, "22.0.0-rc.1");
    }

    #[test]
    fn partial_failure_serializes_as_error_item() {
        let item = dependency_error(
            "bad-project",
            "mod",
            "https://modrinth.com/mod/bad-project",
            "not found",
        );
        let json = serde_json::to_string(&item).unwrap();
        assert!(json.contains(r#""status":"error""#));
        assert!(json.contains(r#""error":"not found""#));
    }

    #[test]
    fn unavailable_dependency_serializes_without_error() {
        let item = dependency_unavailable("rei", "mod", "https://modrinth.com/mod/rei");
        let json = serde_json::to_string(&item).unwrap();
        assert!(json.contains(r#""status":"unavailable""#));
        assert!(!json.contains(r#""error""#));
    }

    #[test]
    fn unavailable_loader_serializes_without_error() {
        let item = loader_unavailable("forge", FORGE_METADATA_URL);
        let json = serde_json::to_string(&item).unwrap();
        assert!(json.contains(r#""status":"unavailable""#));
        assert!(!json.contains(r#""error""#));
    }

    #[test]
    fn unavailable_loader_dependency_serializes_without_error() {
        let item = loader_dependency(
            "forge",
            "loader",
            loader_unavailable("forge", FORGE_METADATA_URL),
        );
        let json = serde_json::to_string(&item).unwrap();
        assert!(json.contains(r#""status":"unavailable""#));
        assert!(!json.contains(r#""error""#));
    }

    #[test]
    fn compatibility_null_shape_contains_requested_entries() {
        let mods = vec!["amber".to_string()];
        let versions = vec!["1.21.1".to_string(), "1.21.4".to_string()];
        let data = compatibility_nulls(&mods, &versions);
        assert!(data.mods["amber"]["1.21.1"].fabric.is_none());
        assert!(data.mods["amber"]["1.21.4"].forge.is_none());
    }

    #[test]
    fn detects_unobfuscated_minecraft_versions() {
        assert!(!is_unobfuscated_minecraft("1.21.4"));
        assert!(!is_unobfuscated_minecraft("26.0"));
        assert!(is_unobfuscated_minecraft("26.1"));
        assert!(is_unobfuscated_minecraft("26.1.2"));
        assert!(is_unobfuscated_minecraft("26.2-pre-1"));
        assert!(is_unobfuscated_minecraft("27.0"));
    }

    #[test]
    fn extracts_forge_and_neoforge_changelog_entries() {
        let forge =
            "65.1\n====\n - 65.1.3 Fixed axe scraping (#10880)\n - 65.1.2 Added tooltip context\n";
        assert_eq!(
            changelog_entry(forge, "65.1.3").as_deref(),
            Some("Fixed axe scraping (#10880)")
        );

        let neoforge =
            " - `26.2.0.72` Mark registries as synced (#3438)\n - `26.2.0.71` Fix boat spawning\n";
        assert_eq!(
            changelog_entry(neoforge, "26.2.0.72").as_deref(),
            Some("Mark registries as synced (#3438)")
        );

        let legacy_neoforge =
            " - `47.1.106` Backport ShieldBlockEvent fix (#1031)\n - `47.1.105` Earlier change\n";
        assert_eq!(
            changelog_entry(legacy_neoforge, "47.1.106").as_deref(),
            Some("Backport ShieldBlockEvent fix (#1031)")
        );
    }

    #[test]
    fn keeps_changelog_explanation_but_drops_authorship_trailers() {
        let changelog = " - `26.2.0.8-beta` Send initial channels (#3277)\n   \n   This fixes a race condition.\n   \n   Co-authored-by: Example <example@example.com>\n - `26.2.0.7-beta` Earlier change\n";
        assert_eq!(
            changelog_entry(changelog, "26.2.0.8-beta").as_deref(),
            Some("Send initial channels (#3277)\nThis fixes a race condition.")
        );
    }

    #[test]
    fn missing_changelog_entries_are_absent() {
        let changelog = " - `26.2.0.71` Fix boat spawning\n";
        assert_eq!(changelog_entry(changelog, "26.2.0.72"), None);
        assert_eq!(changelog_entry("", "26.2.0.72"), None);
    }
}
