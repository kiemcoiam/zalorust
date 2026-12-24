fn main() {
    println!("cargo:rerun-if-changed=../../assets/zalorust.ico");

    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        let ico_path = std::path::Path::new("../../assets/zalorust.ico");
        if ico_path.exists() {
            res.set_icon("../../assets/zalorust.ico");
        }
        res.set("ProductName", "ZaloRust");
        res.set(
            "FileDescription",
            "ZaloRust — Lightweight Pure-Rust Zalo PC Client & E2EE Archiver",
        );
        res.set("LegalCopyright", "ZaloRust Project (MIT OR Apache-2.0)");
        res.set_manifest(
            r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <assemblyIdentity type="win32" name="ZaloRust.Desktop" version="0.1.0.0" processorArchitecture="*" />
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
</assembly>
"#,
        );
        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource compile skipped: {e}");
        }
    }
}
