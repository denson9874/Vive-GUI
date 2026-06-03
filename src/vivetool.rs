use crate::elevated::{ElevatedCommand, ElevatedOutput};
use crate::models::{FeatureStatus, OperationLog, QueryResult, ViveToolInstall};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use serde::Deserialize;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use zip::ZipArchive;

const GITHUB_LATEST_RELEASE: &str =
    "https://api.github.com/repos/thebookisclosed/ViVe/releases/latest";

#[derive(Debug, Clone)]
pub struct ViveToolClient {
    install_dir: PathBuf,
    logs_dir: PathBuf,
    http: reqwest::blocking::Client,
}

impl ViveToolClient {
    pub fn new(install_dir: PathBuf, logs_dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&install_dir)
            .with_context(|| format!("failed to create {}", install_dir.display()))?;
        fs::create_dir_all(&logs_dir)
            .with_context(|| format!("failed to create {}", logs_dir.display()))?;
        let http = reqwest::blocking::Client::builder()
            .user_agent("ViveIdManager/0.1")
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self {
            install_dir,
            logs_dir,
            http,
        })
    }

    pub fn ensure_installed(&self, current: Option<&ViveToolInstall>) -> Result<ViveToolInstall> {
        let release: GithubRelease = self
            .http
            .get(GITHUB_LATEST_RELEASE)
            .send()
            .context("failed to fetch latest ViVeTool release")?
            .error_for_status()
            .context("GitHub returned an error for latest ViVeTool release")?
            .json()
            .context("failed to parse ViVeTool release response")?;

        let asset = choose_asset(&release.assets).ok_or_else(|| {
            anyhow!("no compatible ViVeTool asset found for this CPU architecture")
        })?;

        if let Some(current) = current {
            if current.version == release.tag_name && Path::new(&current.exe_path).exists() {
                return Ok(current.clone());
            }
        }

        let bytes = self
            .http
            .get(&asset.browser_download_url)
            .send()
            .with_context(|| format!("failed to download {}", asset.name))?
            .error_for_status()
            .context("GitHub returned an error while downloading ViVeTool")?
            .bytes()
            .context("failed to read ViVeTool zip")?;

        let version_dir = self.install_dir.join(&release.tag_name);
        fs::create_dir_all(&version_dir)
            .with_context(|| format!("failed to create {}", version_dir.display()))?;
        extract_zip(&bytes, &version_dir)?;

        let exe_path = find_vivetool_exe(&version_dir)
            .ok_or_else(|| anyhow!("downloaded ViVeTool archive did not contain ViVeTool.exe"))?;

        Ok(ViveToolInstall {
            version: release.tag_name,
            asset_name: asset.name.clone(),
            download_url: asset.browser_download_url.clone(),
            exe_path: exe_path.display().to_string(),
            installed_at: Utc::now(),
        })
    }

    pub fn query_id(&self, exe_path: &Path, id: u64) -> QueryResult {
        let id_arg = format!("/id:{id}");
        let output = Command::new(exe_path)
            .args(["/query", &id_arg])
            .current_dir(exe_path.parent().unwrap_or_else(|| Path::new(".")))
            .output();

        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                QueryResult {
                    id,
                    status: parse_query_status(&stdout, &stderr, output.status.code()),
                    stdout,
                    stderr,
                    exit_code: output.status.code(),
                }
            }
            Err(err) => QueryResult {
                id,
                status: FeatureStatus::Unknown,
                stdout: String::new(),
                stderr: err.to_string(),
                exit_code: None,
            },
        }
    }

    pub fn query_ids_elevated(&self, exe_path: &Path, ids: &[u64]) -> Result<Vec<QueryResult>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let script = elevated_query_script(exe_path, ids);
        let output = ElevatedCommand::new(
            "powershell.exe",
            [
                "-NoProfile".to_owned(),
                "-ExecutionPolicy".to_owned(),
                "Bypass".to_owned(),
                "-Command".to_owned(),
                script,
            ],
            exe_path.parent().unwrap_or_else(|| Path::new(".")),
        )
        .run(&self.logs_dir)?;

        Ok(parse_elevated_query_output(ids, output))
    }

    pub fn enable_and_confirm(
        &self,
        exe_path: &Path,
        ids: Vec<u64>,
        create_restore_point: bool,
    ) -> Result<OperationLog> {
        if ids.is_empty() {
            return Err(anyhow!("no ViveTool IDs selected"));
        }

        let started_at = Utc::now();
        let pre_query = ids
            .iter()
            .map(|id| self.query_id(exe_path, *id))
            .collect::<Vec<_>>();

        if create_restore_point {
            self.create_restore_point()?;
        }

        let enable_output = ElevatedCommand::new(
            exe_path,
            ["/enable".to_owned(), format!("/id:{}", join_ids(&ids))],
            exe_path.parent().unwrap_or_else(|| Path::new(".")),
        )
        .run(&self.logs_dir)?;

        let post_query = self.query_ids_elevated(exe_path, &ids)?;

        let mut log = OperationLog {
            started_at,
            finished_at: Utc::now(),
            ids,
            restore_point_requested: create_restore_point,
            pre_query,
            enable_stdout: enable_output.stdout,
            enable_stderr: enable_output.stderr,
            enable_exit_code: enable_output.exit_code,
            post_query,
        };

        if log.enable_exit_code != Some(0) {
            for result in &mut log.post_query {
                if result.status == FeatureStatus::Unknown {
                    result.status = FeatureStatus::RebootMayBeRequired;
                }
            }
        }

        Ok(log)
    }

    fn create_restore_point(&self) -> Result<()> {
        let script = "Checkpoint-Computer -Description 'Vive ID Manager before enabling ViveTool IDs' -RestorePointType 'MODIFY_SETTINGS'";
        let output = ElevatedCommand::new(
            "powershell.exe",
            [
                "-NoProfile".to_owned(),
                "-ExecutionPolicy".to_owned(),
                "Bypass".to_owned(),
                "-Command".to_owned(),
                script.to_owned(),
            ],
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        )
        .run(&self.logs_dir)?;

        if output.exit_code == Some(0) {
            Ok(())
        } else {
            Err(anyhow!(
                "restore point creation failed: {}{}",
                output.stdout,
                output.stderr
            ))
        }
    }
}

pub fn parse_query_status(stdout: &str, stderr: &str, exit_code: Option<i32>) -> FeatureStatus {
    let combined = format!("{stdout}\n{stderr}").to_lowercase();

    if combined.contains("enabled")
        || combined.contains("state: 2")
        || combined.contains("feature state: enabled")
    {
        FeatureStatus::Active
    } else if combined.contains("disabled")
        || combined.contains("state: 1")
        || combined.contains("feature state: disabled")
    {
        FeatureStatus::NotActive
    } else if combined.contains("default")
        || combined.contains("state: 0")
        || combined.contains("not configured")
    {
        FeatureStatus::Default
    } else if exit_code == Some(0) {
        FeatureStatus::Unknown
    } else {
        FeatureStatus::RebootMayBeRequired
    }
}

fn elevated_query_script(exe_path: &Path, ids: &[u64]) -> String {
    let ids = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    format!(
        r#"$exe = {exe}
$ids = '{ids}'.Split(',') | Where-Object {{ $_ }}
foreach ($id in $ids) {{
  Write-Output "VIVE_ID_MANAGER_BEGIN:$id"
  & $exe '/query' "/id:$id"
  Write-Output "VIVE_ID_MANAGER_EXIT:$LASTEXITCODE"
  Write-Output "VIVE_ID_MANAGER_END:$id"
}}
"#,
        exe = ps_quote(&exe_path.display().to_string()),
        ids = ids,
    )
}

fn parse_elevated_query_output(ids: &[u64], output: ElevatedOutput) -> Vec<QueryResult> {
    ids.iter()
        .map(|id| {
            let section = extract_query_section(*id, &output.stdout);
            let exit_code = section
                .lines()
                .find_map(|line| line.strip_prefix("VIVE_ID_MANAGER_EXIT:"))
                .and_then(|value| value.trim().parse::<i32>().ok())
                .or(output.exit_code);
            QueryResult {
                id: *id,
                status: parse_query_status(&section, &output.stderr, exit_code),
                stdout: section,
                stderr: output.stderr.clone(),
                exit_code,
            }
        })
        .collect()
}

fn extract_query_section(id: u64, stdout: &str) -> String {
    let begin = format!("VIVE_ID_MANAGER_BEGIN:{id}");
    let end = format!("VIVE_ID_MANAGER_END:{id}");
    let mut in_section = false;
    let mut section = Vec::new();

    for line in stdout.lines() {
        if line.trim() == begin {
            in_section = true;
            continue;
        }
        if line.trim() == end {
            break;
        }
        if in_section {
            section.push(line);
        }
    }

    section.join("\n")
}

fn join_ids(ids: &[u64]) -> String {
    ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
}

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn choose_asset(assets: &[GithubAsset]) -> Option<&GithubAsset> {
    let wants_arm = cfg!(target_arch = "aarch64");
    let preferred = if wants_arm {
        "SnapdragonArm64"
    } else {
        "IntelAmd"
    };
    assets
        .iter()
        .find(|asset| asset.name.contains(preferred) && asset.name.ends_with(".zip"))
        .or_else(|| assets.iter().find(|asset| asset.name.ends_with(".zip")))
}

fn extract_zip(bytes: &[u8], destination: &Path) -> Result<()> {
    let reader = Cursor::new(bytes);
    let mut archive = ZipArchive::new(reader).context("failed to open ViVeTool zip")?;

    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .context("failed to read zip entry")?;
        let Some(enclosed_name) = file.enclosed_name().map(Path::to_path_buf) else {
            continue;
        };
        let output_path = destination.join(enclosed_name);
        if file.is_dir() {
            fs::create_dir_all(&output_path)
                .with_context(|| format!("failed to create {}", output_path.display()))?;
        } else {
            if let Some(parent) = output_path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create {}", parent.display()))?;
            }
            let mut output = fs::File::create(&output_path)
                .with_context(|| format!("failed to create {}", output_path.display()))?;
            std::io::copy(&mut file, &mut output)
                .with_context(|| format!("failed to extract {}", output_path.display()))?;
        }
    }
    Ok(())
}

fn find_vivetool_exe(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let entries = fs::read_dir(path).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("ViVeTool.exe"))
            {
                return Some(path);
            }
        }
    }
    None
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_enabled_query_output() {
        assert_eq!(
            parse_query_status("Feature state: Enabled", "", Some(0)),
            FeatureStatus::Active
        );
    }

    #[test]
    fn parses_disabled_query_output() {
        assert_eq!(
            parse_query_status("Feature state: Disabled", "", Some(0)),
            FeatureStatus::NotActive
        );
    }

    #[test]
    fn nonzero_unknown_output_means_reboot_or_failure() {
        assert_eq!(
            parse_query_status("", "access denied", Some(1)),
            FeatureStatus::RebootMayBeRequired
        );
    }

    #[test]
    fn parses_elevated_query_sections() {
        let output = ElevatedOutput {
            stdout: "VIVE_ID_MANAGER_BEGIN:12345678\nFeature state: Enabled\nVIVE_ID_MANAGER_EXIT:0\nVIVE_ID_MANAGER_END:12345678\n".to_owned(),
            stderr: String::new(),
            exit_code: Some(0),
        };
        let results = parse_elevated_query_output(&[12345678], output);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, FeatureStatus::Active);
    }

    #[test]
    #[ignore = "live GitHub download check for the official ViVeTool release"]
    fn live_downloads_official_vivetool_release() {
        let temp = tempfile::tempdir().expect("temp dir");
        let client = ViveToolClient::new(temp.path().join("vivetool"), temp.path().join("logs"))
            .expect("client");
        let install = client.ensure_installed(None).expect("install vivetool");

        assert!(!install.version.is_empty());
        assert!(install.asset_name.ends_with(".zip"));
        assert!(Path::new(&install.exe_path).exists());
    }
}
