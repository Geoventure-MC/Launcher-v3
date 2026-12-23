use crate::error::{LauncherError, LauncherResult};
use crate::launch::{sanitize_jvm_args, with_utf8};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
struct VersionJson {
    id: String,
    #[serde(rename = "mainClass")]
    main_class: Option<String>,
    #[serde(rename = "inheritsFrom")]
    inherits_from: Option<String>,
    #[serde(rename = "assetIndex")]
    asset_index: Option<AssetIndex>,
    #[serde(default)]
    libraries: Vec<LibraryEntry>,
    #[serde(default)]
    arguments: Option<ArgumentsSection>,
    #[serde(rename = "javaVersion", default)]
    java_version: Option<JavaVersion>,
}

#[derive(Debug, Deserialize)]
struct JavaVersion {
    #[serde(rename = "majorVersion")]
    major_version: u32,
}

/// Arguments exigés par les versions de Minecraft sur Java 25 et plus (26.x). Sans `StackShadowPages`, le client 26.3
/// plante au démarrage de façon intermittente (0xC0000005). Rien n'est ajouté pour Java 17 et 21.
fn modern_java_args(major: Option<u32>) -> &'static [&'static str] {
    match major {
        Some(v) if v >= 25 => &["-XX:StackShadowPages=32", "--enable-native-access=ALL-UNNAMED"],
        _ => &[],
    }
}

#[derive(Debug, Deserialize)]
struct AssetIndex {
    id: String,
}

#[derive(Debug, Deserialize)]
struct ArgumentsSection {
    #[serde(default)]
    game: Vec<serde_json::Value>,
    #[serde(default)]
    jvm: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct LibraryEntry {
    name: String,
    #[serde(default)]
    downloads: Option<LibraryDownloads>,
    #[serde(default)]
    rules: Vec<OsRule>,
}

#[derive(Debug, Deserialize)]
struct LibraryDownloads {
    artifact: Option<LibraryArtifact>,
}

#[derive(Debug, Deserialize)]
struct LibraryArtifact {
    path: String,
}

#[derive(Debug, Deserialize)]
struct OsRule {
    action: String,
    os: Option<OsRuleTarget>,
}

#[derive(Debug, Deserialize)]
struct OsRuleTarget {
    name: Option<String>,
}

/// Résultat résolu prêt à lancer Minecraft Forge 1.20.1 depuis un dossier `.Nexus` / `.geoventure`.
#[derive(Debug, Clone)]
pub struct ResolvedForgePlan {
    pub main_class: String,
    pub version_id: String,
    pub jvm_args: Vec<String>,
    pub game_args: Vec<String>,
    pub classpath: Vec<PathBuf>,
    pub missing_libraries: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ForgeResolveRequest {
    pub game_dir: PathBuf,
    pub mc_version: String,
    pub loader_build: String,
    pub username: String,
    pub uuid: String,
    pub access_token: String,
    pub ram_min_gb: u32,
    pub ram_max_gb: u32,
    pub extra_jvm_args: Vec<String>,
    pub server_host: Option<String>,
    pub server_port: Option<u16>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Extrait la version Forge pure (ex: `"1.20.1-47.4.23"` -> `"47.4.23"`).
pub fn normalize_forge_version(mc_version: &str, loader_build: &str) -> String {
    let trimmed = loader_build.trim();
    let prefix = format!("{mc_version}-");
    if let Some(stripped) = trimmed.strip_prefix(&prefix) {
        stripped.to_string()
    } else if let Some(stripped) = trimmed.strip_prefix(&format!("{mc_version}-forge-")) {
        stripped.to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn forge_version_id(mc_version: &str, loader_build: &str) -> String {
    let forge_ver = normalize_forge_version(mc_version, loader_build);
    format!("{mc_version}-forge-{forge_ver}")
}

/// Extrait la version NeoForge pure (ex: `"neoforge-21.1.268"` ou `"1.21.1-21.1.268"` -> `"21.1.268"`).
pub fn normalize_neoforge_version(mc_version: &str, loader_build: &str) -> String {
    let trimmed = loader_build.trim();
    if let Some(stripped) = trimmed.strip_prefix("neoforge-") {
        stripped.to_string()
    } else if let Some(stripped) = trimmed.strip_prefix(&format!("{mc_version}-neoforge-")) {
        stripped.to_string()
    } else if let Some(stripped) = trimmed.strip_prefix(&format!("{mc_version}-")) {
        stripped.to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn neoforge_version_id(mc_version: &str, loader_build: &str) -> String {
    let ver = normalize_neoforge_version(mc_version, loader_build);
    format!("neoforge-{ver}")
}

/// Extrait la version Fabric Loader pure (ex: `"fabric-loader-0.16.10-1.21.1"` -> `"0.16.10"`).
pub fn normalize_fabric_version(mc_version: &str, loader_build: &str) -> String {
    let trimmed = loader_build.trim();
    let without_prefix = trimmed.strip_prefix("fabric-loader-").unwrap_or(trimmed);
    let suffix = format!("-{mc_version}");
    without_prefix.strip_suffix(&suffix).unwrap_or(without_prefix).to_string()
}

pub fn fabric_version_id(mc_version: &str, loader_build: &str) -> String {
    let ver = normalize_fabric_version(mc_version, loader_build);
    format!("fabric-loader-{ver}-{mc_version}")
}

/// Mojang a remplacé `--server`/`--port` par `--quickPlayMultiplayer` à partir de Minecraft 1.20.
/// Forge 1.20.1 maintient la compatibilité `--server`/`--port`, mais NeoForge, Fabric et Vanilla 1.20+
/// exigent `--quickPlayMultiplayer host:port`.
fn uses_quick_play_multiplayer(mc_version: &str, loader_kind: &str) -> bool {
    if loader_kind == "forge" {
        return false;
    }
    let mut parts = mc_version.split('.');
    let major: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    major >= 2 || (major == 1 && minor >= 20)
}

fn current_mojang_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

fn library_allowed_for_current_os(rules: &[OsRule]) -> bool {
    if rules.is_empty() {
        return true;
    }
    let os = current_mojang_os();
    let mut allowed = false;
    for rule in rules {
        let matches_os = match &rule.os {
            None => true,
            Some(target) => target.name.as_deref().map(|n| n == os).unwrap_or(true),
        };
        if matches_os {
            allowed = rule.action == "allow";
        }
    }
    allowed
}

/// Convertit une coordonnée Maven `group:artifact:version[:classifier]` en chemin relatif `.jar`.
pub fn maven_coord_to_rel_path(coord: &str) -> Option<String> {
    let parts: Vec<&str> = coord.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let group_path = parts[0].replace('.', "/");
    let artifact = parts[1];
    let version = parts[2];
    let filename = if parts.len() >= 4 {
        format!("{artifact}-{version}-{}.jar", parts[3])
    } else {
        format!("{artifact}-{version}.jar")
    };
    Some(format!("{group_path}/{artifact}/{version}/{filename}"))
}

fn maven_key(coord: &str) -> String {
    let parts: Vec<&str> = coord.split(':').collect();
    if parts.len() >= 4 {
        format!("{}:{}:{}", parts[0], parts[1], parts[3])
    } else if parts.len() >= 2 {
        format!("{}:{}", parts[0], parts[1])
    } else {
        coord.to_string()
    }
}

fn extract_string_args(values: &[serde_json::Value]) -> Vec<String> {
    values
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect()
}

fn find_loader_json(game_dir: &Path, loader_kind: &str, version_id: &str) -> Option<PathBuf> {
    let candidates = [
        game_dir
            .join("loader")
            .join(loader_kind)
            .join("versions")
            .join(version_id)
            .join(format!("{version_id}.json")),
        game_dir
            .join("versions")
            .join(version_id)
            .join(format!("{version_id}.json")),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn resolve_library_on_disk(game_dir: &Path, loader_kind: Option<&str>, rel_path: &str) -> Option<PathBuf> {
    if let Some(kind) = loader_kind {
        let loader_lib = game_dir.join("loader").join(kind).join("libraries").join(rel_path);
        if loader_lib.is_file() {
            return Some(loader_lib);
        }
    }
    let main_lib = game_dir.join("libraries").join(rel_path);
    if main_lib.is_file() {
        return Some(main_lib);
    }
    None
}

fn substitute_vars(input: &str, vars: &HashMap<&str, String>) -> String {
    let mut out = input.to_string();
    for (k, v) in vars {
        let token = format!("${{{k}}}");
        if out.contains(&token) {
            out = out.replace(&token, v);
        }
    }
    out
}

/// Résout le classpath complet et tous les arguments JVM + jeu pour Forge (compatibilité).
pub fn resolve_installed_forge_plan(req: &ForgeResolveRequest) -> LauncherResult<ResolvedForgePlan> {
    resolve_installed_loader_plan(req, "forge", true)
}

/// Résout le plan de lancement complet pour Forge, NeoForge, Fabric ou Vanilla.
pub fn resolve_installed_loader_plan(
    req: &ForgeResolveRequest,
    loader_type: &str,
    loader_enable: bool,
) -> LauncherResult<ResolvedForgePlan> {
    let kind = if !loader_enable || loader_type.eq_ignore_ascii_case("vanilla") {
        "vanilla"
    } else if loader_type.eq_ignore_ascii_case("neoforge") {
        "neoforge"
    } else if loader_type.eq_ignore_ascii_case("fabric") {
        "fabric"
    } else if loader_type.eq_ignore_ascii_case("forge") {
        "forge"
    } else {
        return Err(LauncherError::InvalidLaunchConfig(format!(
            "Loader « {loader_type} » non pris en charge (utilisez Forge, NeoForge, Fabric ou Vanilla)."
        )));
    };

    let (loader_json, vanilla_json, parent_id): (Option<VersionJson>, Option<VersionJson>, String) =
        if kind == "vanilla" {
            let vanilla_json_path = req
                .game_dir
                .join("versions")
                .join(&req.mc_version)
                .join(format!("{}.json", req.mc_version));
            if !vanilla_json_path.is_file() {
                return Err(LauncherError::InvalidLaunchConfig(format!(
                    "Profil Minecraft Vanilla introuvable : {}.json dans {}",
                    req.mc_version,
                    req.game_dir.display()
                )));
            }
            let raw = std::fs::read_to_string(&vanilla_json_path)?;
            let vj: VersionJson = serde_json::from_str(&raw)?;
            let pid = vj.id.clone();
            (None, Some(vj), pid)
        } else {
            let version_id = match kind {
                "neoforge" => neoforge_version_id(&req.mc_version, &req.loader_build),
                "fabric" => fabric_version_id(&req.mc_version, &req.loader_build),
                _ => forge_version_id(&req.mc_version, &req.loader_build),
            };
            let loader_json_path = find_loader_json(&req.game_dir, kind, &version_id).ok_or_else(|| {
                LauncherError::InvalidLaunchConfig(format!(
                    "Profil {kind} introuvable : {version_id}.json dans {}",
                    req.game_dir.display()
                ))
            })?;
            let loader_raw = std::fs::read_to_string(&loader_json_path)?;
            let lj: VersionJson = serde_json::from_str(&loader_raw)?;
            let pid = lj
                .inherits_from
                .clone()
                .unwrap_or_else(|| req.mc_version.clone());
            let vanilla_json_path = req
                .game_dir
                .join("versions")
                .join(&pid)
                .join(format!("{pid}.json"));
            let vj: Option<VersionJson> = if vanilla_json_path.is_file() {
                let raw = std::fs::read_to_string(&vanilla_json_path)?;
                Some(serde_json::from_str(&raw)?)
            } else {
                None
            };
            (Some(lj), vj, pid)
        };

    // Résolution des librairies : le loader est prioritaire sur Vanilla pour une même coordonnée Maven
    let mut seen_keys = HashSet::<String>::new();
    let mut classpath = Vec::<PathBuf>::new();
    let mut missing_libraries = Vec::<String>::new();
    let loader_kind_opt = (kind != "vanilla").then_some(kind);

    let mut collect_libs = |libs: &[LibraryEntry]| {
        for lib in libs {
            if !library_allowed_for_current_os(&lib.rules) {
                continue;
            }
            let key = maven_key(&lib.name);
            if !seen_keys.insert(key) {
                continue;
            }
            let rel = lib
                .downloads
                .as_ref()
                .and_then(|d| d.artifact.as_ref())
                .map(|a| a.path.clone())
                .or_else(|| maven_coord_to_rel_path(&lib.name));

            if let Some(rel_path) = rel {
                if let Some(found) = resolve_library_on_disk(&req.game_dir, loader_kind_opt, &rel_path) {
                    classpath.push(found);
                } else {
                    missing_libraries.push(rel_path);
                }
            }
        }
    };

    if let Some(lj) = &loader_json {
        collect_libs(&lj.libraries);
    }
    if let Some(v) = &vanilla_json {
        collect_libs(&v.libraries);
    }

    let client_jar = req
        .game_dir
        .join("versions")
        .join(&parent_id)
        .join(format!("{parent_id}.jar"));
    if client_jar.is_file() {
        classpath.push(client_jar);
    }

    let cp_sep = if cfg!(target_os = "windows") { ";" } else { ":" };
    let classpath_str = classpath
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(cp_sep);

    // Dossier des librairies du loader (utilisé par -DlibraryDirectory et -p dans Forge / NeoForge)
    let lib_dir = loader_kind_opt
        .map(|k| req.game_dir.join("loader").join(k).join("libraries"))
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| req.game_dir.join("libraries"));
    let natives_dir = req
        .game_dir
        .join("versions")
        .join(&parent_id)
        .join("natives");
    let assets_dir = req.game_dir.join("assets");
    let asset_index = vanilla_json
        .as_ref()
        .and_then(|v| v.asset_index.as_ref())
        .map(|a| a.id.clone())
        .unwrap_or_else(|| "5".to_string());

    let mut vars = HashMap::<&str, String>::new();
    vars.insert("library_directory", lib_dir.to_string_lossy().to_string());
    vars.insert("classpath_separator", cp_sep.to_string());
    // Le jar vanilla du classpath est `versions/<mc>/<mc>.jar` : `${version_name}.jar` doit le
    // désigner pour que Forge l'exclue (`-DignoreList`), sinon deux modules « minecraft » se
    // chargent et le jeu plante. Même valeur que l'ancien launcher (minecraft-java-core).
    vars.insert("version_name", parent_id.clone());
    vars.insert("natives_directory", natives_dir.to_string_lossy().to_string());
    vars.insert("launcher_name", "NexusLauncher".to_string());
    vars.insert("launcher_version", "2.0".to_string());
    vars.insert("classpath", classpath_str.clone());
    vars.insert("auth_player_name", req.username.clone());
    vars.insert("auth_uuid", req.uuid.clone());
    vars.insert("auth_access_token", req.access_token.clone());
    vars.insert("game_directory", req.game_dir.to_string_lossy().to_string());
    vars.insert("assets_root", assets_dir.to_string_lossy().to_string());
    vars.insert("assets_index_name", asset_index);
    vars.insert("user_type", "mojang".to_string());
    vars.insert("version_type", "release".to_string());
    vars.insert("auth_session", req.access_token.clone());
    vars.insert("auth_xuid", req.access_token.clone());
    vars.insert("clientid", req.access_token.clone());
    vars.insert("user_properties", "{}".to_string());
    vars.insert("game_assets", assets_dir.to_string_lossy().to_string());

    let ram_max = req.ram_max_gb.max(1);
    let ram_min = req.ram_min_gb.clamp(1, ram_max);

    let mut jvm_args = vec![
        format!("-Xms{}M", ram_min * 1024),
        format!("-Xmx{}M", ram_max * 1024),
    ];
    jvm_args.extend(with_utf8(sanitize_jvm_args(&req.extra_jvm_args)));
    let natives = natives_dir.to_string_lossy().to_string();
    jvm_args.push(format!("-Djava.library.path={natives}"));
    jvm_args.push(format!("-Djna.tmpdir={natives}"));
    jvm_args.push(format!("-Dorg.lwjgl.system.SharedLibraryExtractPath={natives}"));
    jvm_args.push(format!("-Dio.netty.native.workdir={natives}"));
    jvm_args.push("-Dfml.ignoreInvalidMinecraftCertificates=true".to_string());
    jvm_args.push("-Dminecraft.launcher.brand=Nexus".to_string());
    jvm_args.push("-Dminecraft.launcher.version=2.0".to_string());
    let java_major = vanilla_json
        .as_ref()
        .and_then(|v| v.java_version.as_ref())
        .map(|j| j.major_version);
    jvm_args.extend(modern_java_args(java_major).iter().map(|a| a.to_string()));
    if cfg!(target_os = "macos") {
        jvm_args.push("-XstartOnFirstThread".to_string());
    } else if cfg!(target_os = "windows") {
        jvm_args.push(
            "-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump"
                .to_string(),
        );
    } else {
        jvm_args.push("-Xss1M".to_string());
    }

    if let Some(lj) = &loader_json {
        if let Some(args_sec) = &lj.arguments {
            for raw in extract_string_args(&args_sec.jvm) {
                jvm_args.push(substitute_vars(&raw, &vars));
            }
        }
    }
    jvm_args.push("-cp".to_string());
    jvm_args.push(classpath_str);

    let resolved_version_id = loader_json
        .as_ref()
        .map(|lj| lj.id.clone())
        .unwrap_or_else(|| parent_id.clone());

    let mut game_args = Vec::<String>::new();
    if let Some(v) = &vanilla_json {
        if let Some(args_sec) = &v.arguments {
            for raw in extract_string_args(&args_sec.game) {
                game_args.push(substitute_vars(&raw, &vars));
            }
        }
    }
    if game_args.is_empty() {
        game_args.extend([
            "--username".into(),
            req.username.clone(),
            "--version".into(),
            resolved_version_id.clone(),
            "--gameDir".into(),
            req.game_dir.to_string_lossy().to_string(),
            "--assetsDir".into(),
            assets_dir.to_string_lossy().to_string(),
            "--assetIndex".into(),
            vars.get("assets_index_name").cloned().unwrap_or_else(|| "5".into()),
            "--uuid".into(),
            req.uuid.clone(),
            "--accessToken".into(),
            req.access_token.clone(),
            "--userType".into(),
            "mojang".into(),
            "--versionType".into(),
            "release".into(),
        ]);
    }
    if let Some(lj) = &loader_json {
        if let Some(args_sec) = &lj.arguments {
            for raw in extract_string_args(&args_sec.game) {
                game_args.push(substitute_vars(&raw, &vars));
            }
        }
    }

    if let (Some(w), Some(h)) = (req.width, req.height) {
        if w > 0 && h > 0 {
            game_args.push("--width".into());
            game_args.push(w.to_string());
            game_args.push("--height".into());
            game_args.push(h.to_string());
        }
    }

    if let Some(host) = req.server_host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !host.chars().any(|c| c.is_whitespace() || c.is_control()) {
            if uses_quick_play_multiplayer(&req.mc_version, kind) {
                let target = match req.server_port.filter(|p| *p != 25565) {
                    Some(port) => format!("{host}:{port}"),
                    None => host.to_string(),
                };
                game_args.push("--quickPlayMultiplayer".into());
                game_args.push(target);
            } else {
                game_args.push("--server".into());
                game_args.push(host.to_string());
                if let Some(port) = req.server_port.filter(|p| *p != 25565) {
                    game_args.push("--port".into());
                    game_args.push(port.to_string());
                }
            }
        }
    }

    let main_class = loader_json
        .as_ref()
        .and_then(|lj| lj.main_class.clone())
        .or_else(|| vanilla_json.as_ref().and_then(|v| v.main_class.clone()))
        .unwrap_or_else(|| {
            if kind == "vanilla" {
                "net.minecraft.client.main.Main".to_string()
            } else {
                "cpw.mods.bootstraplauncher.BootstrapLauncher".to_string()
            }
        });

    Ok(ResolvedForgePlan {
        main_class,
        version_id: resolved_version_id,
        jvm_args,
        game_args,
        classpath,
        missing_libraries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modern_java_args_only_from_java_25() {
        assert!(super::modern_java_args(None).is_empty());
        assert!(super::modern_java_args(Some(17)).is_empty());
        assert!(super::modern_java_args(Some(21)).is_empty());
        assert!(super::modern_java_args(Some(25)).contains(&"-XX:StackShadowPages=32"));
    }

    #[test]
    fn java_version_is_read_from_mojang_json() {
        let v: super::VersionJson =
            serde_json::from_str(r#"{"id":"26.3","javaVersion":{"component":"x","majorVersion":25}}"#).unwrap();
        assert_eq!(v.java_version.unwrap().major_version, 25);
        let old: super::VersionJson = serde_json::from_str(r#"{"id":"1.20.1"}"#).unwrap();
        assert!(old.java_version.is_none());
    }

    #[test]
    fn normalize_forge_version_handles_both_panel_formats() {
        assert_eq!(normalize_forge_version("1.20.1", "1.20.1-47.4.23"), "47.4.23");
        assert_eq!(normalize_forge_version("1.20.1", "47.4.23"), "47.4.23");
        assert_eq!(
            forge_version_id("1.20.1", "1.20.1-47.4.23"),
            "1.20.1-forge-47.4.23"
        );
    }

    #[test]
    fn resolve_installed_forge_plan_reads_nexus_layout_and_substitutes_vars() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let forge_ver_dir = root.join("loader/forge/versions/1.20.1-forge-47.4.23");
        std::fs::create_dir_all(&forge_ver_dir).unwrap();
        let lib_path = root.join("loader/forge/libraries/cpw/mods/securejarhandler/2.1.10/securejarhandler-2.1.10.jar");
        std::fs::create_dir_all(lib_path.parent().unwrap()).unwrap();
        std::fs::write(&lib_path, b"jar").unwrap();

        let forge_json = r#"{
            "id": "1.20.1-forge-47.4.23",
            "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
            "inheritsFrom": "1.20.1",
            "arguments": {
                "jvm": ["-DlibraryDirectory=${library_directory}", "-DignoreList=client-extra,${version_name}.jar", "--add-modules", "ALL-MODULE-PATH"],
                "game": ["--launchTarget", "forgeclient", "--fml.forgeVersion", "47.4.23"]
            },
            "libraries": [
                {
                    "name": "cpw.mods:securejarhandler:2.1.10",
                    "downloads": {
                        "artifact": {
                            "path": "cpw/mods/securejarhandler/2.1.10/securejarhandler-2.1.10.jar"
                        }
                    }
                }
            ]
        }"#;
        std::fs::write(forge_ver_dir.join("1.20.1-forge-47.4.23.json"), forge_json).unwrap();

        let plan = resolve_installed_forge_plan(&ForgeResolveRequest {
            game_dir: root.to_path_buf(),
            mc_version: "1.20.1".into(),
            loader_build: "1.20.1-47.4.23".into(),
            username: "GeoventurePlayer".into(),
            uuid: "11111111-2222-3333-4444-555555555555".into(),
            access_token: "az-token".into(),
            ram_min_gb: 3,
            ram_max_gb: 6,
            extra_jvm_args: vec!["-XX:+UseG1GC".into()],
            server_host: Some("play.geoventure.fr".into()),
            server_port: Some(2086),
            width: Some(1280),
            height: Some(720),
        })
        .unwrap();

        assert_eq!(plan.main_class, "cpw.mods.bootstraplauncher.BootstrapLauncher");
        assert_eq!(plan.classpath.len(), 1);
        assert!(plan.missing_libraries.is_empty());
        assert!(plan.jvm_args.iter().any(|a| a.starts_with("-DlibraryDirectory=") && !a.contains("${")));
        assert!(plan.jvm_args.contains(&"-DignoreList=client-extra,1.20.1.jar".to_string()));
        assert!(plan.game_args.contains(&"--port".to_string()));
        assert!(plan.game_args.contains(&"2086".to_string()));
    }

    #[test]
    fn resolve_neoforge_fabric_and_vanilla_plans_with_quickplay() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // 1. NeoForge 21.1.268 (Pokéland)
        let nf_dir = root.join("loader/neoforge/versions/neoforge-21.1.268");
        std::fs::create_dir_all(&nf_dir).unwrap();
        let nf_lib = root.join("loader/neoforge/libraries/cpw/mods/bootstraplauncher/2.0.2/bootstraplauncher-2.0.2.jar");
        std::fs::create_dir_all(nf_lib.parent().unwrap()).unwrap();
        std::fs::write(&nf_lib, b"jar").unwrap();
        let nf_json = r#"{
            "id": "neoforge-21.1.268",
            "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
            "inheritsFrom": "1.21.1",
            "arguments": {
                "jvm": ["-DlibraryDirectory=${library_directory}", "-DignoreList=client-extra,${version_name}.jar"],
                "game": ["--fml.neoForgeVersion", "21.1.268", "--launchTarget", "forgeclient"]
            },
            "libraries": [
                {"name": "cpw.mods:bootstraplauncher:2.0.2", "downloads": {"artifact": {"path": "cpw/mods/bootstraplauncher/2.0.2/bootstraplauncher-2.0.2.jar"}}}
            ]
        }"#;
        std::fs::write(nf_dir.join("neoforge-21.1.268.json"), nf_json).unwrap();

        let nf_plan = resolve_installed_loader_plan(
            &ForgeResolveRequest {
                game_dir: root.to_path_buf(),
                mc_version: "1.21.1".into(),
                loader_build: "21.1.268".into(),
                username: "Trainer".into(),
                uuid: "11111111-2222-3333-4444-555555555555".into(),
                access_token: "tok".into(),
                ram_min_gb: 3,
                ram_max_gb: 6,
                extra_jvm_args: vec![],
                server_host: Some("82.64.91.24".into()),
                server_port: Some(2093),
                width: None,
                height: None,
            },
            "neoForge",
            true,
        )
        .unwrap();
        assert_eq!(nf_plan.version_id, "neoforge-21.1.268");
        assert!(nf_plan.missing_libraries.is_empty());
        assert!(nf_plan.jvm_args.iter().any(|a| a.contains("neoforge") && a.starts_with("-DlibraryDirectory=")));
        assert!(nf_plan.game_args.contains(&"--quickPlayMultiplayer".to_string()));
        assert!(nf_plan.game_args.contains(&"82.64.91.24:2093".to_string()));

        // 2. Vanilla (Elandor 26.3)
        let van_dir = root.join("versions/26.3");
        std::fs::create_dir_all(&van_dir).unwrap();
        std::fs::write(van_dir.join("26.3.jar"), b"mc").unwrap();
        std::fs::write(
            van_dir.join("26.3.json"),
            r#"{"id":"26.3","mainClass":"net.minecraft.client.main.Main","libraries":[]}"#,
        )
        .unwrap();
        let van_plan = resolve_installed_loader_plan(
            &ForgeResolveRequest {
                game_dir: root.to_path_buf(),
                mc_version: "26.3".into(),
                loader_build: String::new(),
                username: "Hero".into(),
                uuid: "11111111-2222-3333-4444-555555555555".into(),
                access_token: "tok".into(),
                ram_min_gb: 2,
                ram_max_gb: 4,
                extra_jvm_args: vec![],
                server_host: Some("82.64.91.24".into()),
                server_port: Some(2092),
                width: None,
                height: None,
            },
            "forge",
            false,
        )
        .unwrap();
        assert_eq!(van_plan.main_class, "net.minecraft.client.main.Main");
        assert_eq!(van_plan.version_id, "26.3");
        assert!(van_plan.game_args.contains(&"--quickPlayMultiplayer".to_string()));
        assert!(van_plan.game_args.contains(&"82.64.91.24:2092".to_string()));

        // 3. Normalization helpers
        assert_eq!(normalize_neoforge_version("1.21.1", "neoforge-21.1.268"), "21.1.268");
        assert_eq!(normalize_fabric_version("1.21.1", "fabric-loader-0.16.10-1.21.1"), "0.16.10");
        assert_eq!(fabric_version_id("1.21.1", "0.16.10"), "fabric-loader-0.16.10-1.21.1");
    }
}
