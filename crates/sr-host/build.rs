//! Gives the Windows host program its icon, version info and manifest.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The same as the Mac and Android apps carry.
const VERSION: &str = "0.7.1";

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
    </windowsSettings>
  </application>
</assembly>
"#;

fn resources(icon: &Path, manifest: &Path) -> String {
    let quoted = |path: &Path| path.display().to_string().replace('\\', "/");
    let numbers = VERSION.replace('.', ",");
    format!(
        r#"1 ICON "{}"
1 24 "{}"
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040704b0"
    BEGIN
      VALUE "FileDescription", "Fernlicht Host"
      VALUE "ProductName", "Fernlicht"
      VALUE "FileVersion", "{VERSION}"
      VALUE "ProductVersion", "{VERSION}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x407, 1200
  END
END
"#,
        quoted(icon),
        quoted(manifest)
    )
}

fn compile(out: &Path, icon: &Path) -> Result<PathBuf, String> {
    let manifest = out.join("fernlicht-host.manifest");
    let script = out.join("fernlicht-host.rc");
    let object = out.join("fernlicht-host.o");
    std::fs::write(&manifest, MANIFEST).map_err(|e| e.to_string())?;
    std::fs::write(&script, resources(icon, &manifest)).map_err(|e| e.to_string())?;
    let mut why = String::new();
    for windres in ["x86_64-w64-mingw32-windres", "windres"] {
        match Command::new(windres).arg(&script).arg(&object).output() {
            Ok(done) if done.status.success() => return Ok(object),
            Ok(done) => {
                why = String::from_utf8_lossy(&done.stderr)
                    .trim()
                    .replace('\n', " ")
            }
            Err(e) if why.is_empty() => why = format!("{windres}: {e}"),
            Err(_) => {}
        }
    }
    Err(why)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=FERNLICHT_VERSION={VERSION}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/Fernlicht.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    match compile(&out, &icon) {
        Ok(object) => println!(
            "cargo:rustc-link-arg-bin=fernlicht-host={}",
            object.display()
        ),
        Err(why) => println!("cargo:warning=fernlicht-host gets no icon: {why}"),
    }
}
