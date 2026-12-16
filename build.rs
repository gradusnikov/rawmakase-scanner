fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=assets/scanner.ico");
    println!("cargo:rerun-if-env-changed=RC_PATH");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        winresource::WindowsResource::new()
            .set_icon("assets/scanner.ico")
            .set("ProductName", "RAWmakase Scanner")
            .set("FileDescription", "RAWmakase Scanner")
            .set("OriginalFilename", "rawmakase-scanner.exe")
            .compile_for("rawmakase-scanner")?;
    }
    Ok(())
}
