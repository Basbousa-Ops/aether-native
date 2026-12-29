fn main() {
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/aether_icon.ico");
        res.set("ProductName", "Aether Native");
        res.set("FileDescription", "Aether Native — Pure Rust Liquid Glass Music Player");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Failed to embed Windows icon resource: {e}");
        }
    }
}
