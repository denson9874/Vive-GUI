use anyhow::{anyhow, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ElevatedCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ElevatedOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
}

impl ElevatedCommand {
    pub fn new(
        program: impl Into<PathBuf>,
        args: impl IntoIterator<Item = impl Into<String>>,
        working_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            working_dir: working_dir.into(),
        }
    }

    pub fn run(&self, scratch_dir: &Path) -> Result<ElevatedOutput> {
        fs::create_dir_all(scratch_dir)
            .with_context(|| format!("failed to create {}", scratch_dir.display()))?;

        let id = Uuid::new_v4().to_string();
        let script_path = scratch_dir.join(format!("{id}.ps1"));
        let stdout_path = scratch_dir.join(format!("{id}.stdout.txt"));
        let stderr_path = scratch_dir.join(format!("{id}.stderr.txt"));
        let exit_path = scratch_dir.join(format!("{id}.exit.txt"));

        fs::write(
            &script_path,
            elevated_script(
                &self.program,
                &self.args,
                &self.working_dir,
                &stdout_path,
                &stderr_path,
                &exit_path,
            ),
        )
        .with_context(|| format!("failed to write {}", script_path.display()))?;

        let command = format!(
            "$p = Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File',{}) -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
            ps_quote(&script_path.display().to_string())
        );

        let child = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &command,
            ])
            .output()
            .context("failed to launch elevated PowerShell process")?;

        if !child.status.success() && !exit_path.exists() {
            let stderr = String::from_utf8_lossy(&child.stderr).into_owned();
            return Err(anyhow!("elevated process did not complete: {stderr}"));
        }

        let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
        let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
        let exit_code = fs::read_to_string(&exit_path)
            .ok()
            .and_then(|value| value.trim().parse::<i32>().ok());

        let _ = fs::remove_file(script_path);
        Ok(ElevatedOutput {
            stdout,
            stderr,
            exit_code,
        })
    }
}

fn elevated_script(
    program: &Path,
    args: &[String],
    working_dir: &Path,
    stdout_path: &Path,
    stderr_path: &Path,
    exit_path: &Path,
) -> String {
    let arguments = windows_join_args(args);
    format!(
        r#"$ErrorActionPreference = 'Continue'
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = {program}
$psi.WorkingDirectory = {working_dir}
$psi.Arguments = {arguments}
$psi.UseShellExecute = $false
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$process = [System.Diagnostics.Process]::Start($psi)
$stdout = $process.StandardOutput.ReadToEnd()
$stderr = $process.StandardError.ReadToEnd()
$process.WaitForExit()
Set-Content -LiteralPath {stdout_path} -Value $stdout -Encoding UTF8
Set-Content -LiteralPath {stderr_path} -Value $stderr -Encoding UTF8
Set-Content -LiteralPath {exit_path} -Value $process.ExitCode -Encoding ASCII
exit $process.ExitCode
"#,
        program = ps_quote(&program.display().to_string()),
        working_dir = ps_quote(&working_dir.display().to_string()),
        arguments = ps_quote(&arguments),
        stdout_path = ps_quote(&stdout_path.display().to_string()),
        stderr_path = ps_quote(&stderr_path.display().to_string()),
        exit_path = ps_quote(&exit_path.display().to_string()),
    )
}

fn windows_join_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| windows_quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn windows_quote_arg(arg: &str) -> String {
    if arg.is_empty() || arg.contains([' ', '\t', '"']) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_owned()
    }
}

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_powershell_strings() {
        assert_eq!(ps_quote("C:\\O'Brien\\app.exe"), "'C:\\O''Brien\\app.exe'");
    }

    #[test]
    fn quotes_windows_args_with_spaces() {
        assert_eq!(
            windows_join_args(&["/id:123".to_owned(), "hello world".to_owned()]),
            "/id:123 \"hello world\""
        );
    }
}
