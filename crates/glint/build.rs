const UIACCESS_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="true"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-env-changed=GLINT_UIACCESS");
    println!("cargo:rerun-if-changed=../../assets/glint.ico");
    // Exe icon and version info (Explorer, Start menu, Task Manager).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/glint.ico");
        res.set("FileDescription", "Glint");
        res.set("ProductName", "Glint");
        // The installed build (glint-ua.exe, see tools/build.ps1): UIAccess lets the hotkey and
        // the overlay work over apps that run as administrator. Windows starts it only when it is
        // signed and in Program Files, so dev and test builds are built without it.
        if std::env::var("GLINT_UIACCESS").as_deref() == Ok("1") {
            res.set_manifest(UIACCESS_MANIFEST);
        }
        res.compile().expect("embed the Windows resources");
    }
}
