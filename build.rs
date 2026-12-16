fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("logo.ico");
        res.set("ProductName", "GTA VI RPC");
        res.set("FileDescription", "Discord Rich Presence for GTA VI on PC");
        // Common Controls 6 (the .asi notice's task dialog, src/migrate.rs, looks it up at run time) and no elevation
        res.set_manifest(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#);
        // the icon and the manifest are part of the release: a build without them must fail, not warn
        if let Err(e) = res.compile() {
            panic!("resources not embedded: {e}");
        }
    }
    println!("cargo:rerun-if-changed=logo.ico");
}
