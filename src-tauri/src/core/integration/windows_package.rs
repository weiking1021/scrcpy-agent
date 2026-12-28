//! Serializes unsigned Windows identity registration, including the temporary
//! Developer Mode change shared by the Explorer menu and widget provider.

use std::{path::Path, process::Command, sync::Mutex};

static REGISTRATION: Mutex<()> = Mutex::new(());
const REGISTER: &str = include_str!("../../../windows-package/register.ps1");

pub fn apply(enabled: bool, directory: &Path, external: &Path, name: &str) -> Result<(), String> {
    let _registration = REGISTRATION.lock().unwrap();
    std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let script = directory.join("register.ps1");
    if !std::fs::read(&script).is_ok_and(|old| old == REGISTER.as_bytes()) {
        std::fs::write(&script, REGISTER).map_err(|e| e.to_string())?;
    }
    let system = std::env::var_os("SystemRoot").ok_or("SystemRoot is not set")?;
    let powershell = Path::new(&system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    use std::os::windows::process::CommandExt;
    let output = Command::new(powershell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(script)
        .args(["-Action", if enabled { "Enable" } else { "Disable" }])
        .arg("-ManifestPath")
        .arg(directory.join("AppxManifest.xml"))
        .arg("-ExternalLocation")
        .arg(external)
        .args(["-PackageName", name])
        .creation_flags(0x08000000)
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// Runs the real `register.ps1` with the package commands replaced by PowerShell functions
/// (a function wins over a cmdlet of the same name), so nothing is registered or removed and
/// no permission is asked. Names and versions are invented.
#[cfg(test)]
mod tests {
    use super::REGISTER;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const HARNESS: &str = r#"
param($Script, $Action, $Manifest, $External, $Log, $InstalledVersion, $InstalledLocation)
$global:log = $Log
$global:installed = [pscustomobject]@{ PackageFullName = "Invented_$InstalledVersion"; Version = $InstalledVersion; InstallLocation = $InstalledLocation }
function global:Get-AppxPackage { param($Name) $global:installed }
function global:Remove-AppxPackage { process { Add-Content -LiteralPath $global:log 'remove'; $global:installed = $null } }
function global:Add-AppxPackage {
    param($Path, [switch]$Register, $ExternalLocation, [switch]$ForceApplicationShutdown, [switch]$ForceUpdateFromAnyVersion)
    Add-Content -LiteralPath $global:log 'add'
    $version = ([xml](Get-Content -LiteralPath $Path -Raw)).Package.Identity.Version
    # What Windows does (0x80073D0B): one version cannot be at two places.
    if ($global:installed -and $global:installed.Version -eq $version -and $global:installed.InstallLocation -ne $ExternalLocation) { throw 'already installed at another external location' }
    $global:installed = [pscustomobject]@{ PackageFullName = "Invented_$version"; Version = $version; InstallLocation = $ExternalLocation }
}
function global:Get-ItemProperty { [pscustomobject]@{ AllowDevelopmentWithoutDevLicense = 1 } }
function global:Start-Process { Add-Content -LiteralPath $global:log 'start'; throw 'not a valid application for this platform' }
& $Script -Action $Action -ManifestPath $Manifest -ExternalLocation $External -PackageName 'ScrcpyAgent.Widget'
exit $LASTEXITCODE
"#;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("scrcpy-agent-register-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Returns whether the script succeeded, and the package commands it used in order.
    fn run(name: &str, action: &str, installed_version: &str, installed_here: bool) -> (bool, Vec<String>) {
        let root = scratch(name);
        let new = root.join("new");
        let installed = if installed_here { new.clone() } else { root.join("old") };
        std::fs::create_dir_all(&new).unwrap();
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(installed.join("ScrcpyAgent.Widget.exe"), b"x").unwrap();
        std::fs::write(new.join("AppxManifest.xml"), r#"<Package><Identity Version="1.2.3.0" /></Package>"#).unwrap();
        std::fs::write(root.join("register.ps1"), REGISTER).unwrap();
        std::fs::write(root.join("harness.ps1"), HARNESS).unwrap();
        let log = root.join("calls.log");
        let system = std::env::var_os("SystemRoot").unwrap();
        let mut child = Command::new(Path::new(&system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(root.join("harness.ps1"))
            .arg("-Script").arg(root.join("register.ps1"))
            .args(["-Action", action])
            .arg("-Manifest").arg(new.join("AppxManifest.xml"))
            .arg("-External").arg(&new)
            .arg("-Log").arg(&log)
            .args(["-InstalledVersion", installed_version])
            .arg("-InstalledLocation").arg(&installed)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .spawn()
            .unwrap();
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() > Duration::from_secs(60) {
                let _ = child.kill();
                panic!("the script did not end");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let calls = std::fs::read_to_string(&log).unwrap_or_default().lines().map(str::to_owned).collect();
        (status.success(), calls)
    }

    #[test]
    fn a_widget_from_another_folder_is_removed_first_only_when_the_version_is_the_same() {
        // A newer version updates in place, so that pinned widgets stay.
        assert_eq!(run("upgrade", "Enable", "1.2.2.0", false), (true, vec!["add".to_string()]));
        assert_eq!(run("same-version", "Enable", "1.2.3.0", false), (true, vec!["remove".to_string(), "add".to_string()]));
    }

    #[test]
    fn switching_off_removes_the_widget_even_when_its_program_cannot_run() {
        assert_eq!(run("broken-program", "Disable", "1.2.3.0", true), (true, vec!["start".to_string(), "remove".to_string()]));
    }
}
