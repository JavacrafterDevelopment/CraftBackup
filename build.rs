fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/craftbackup.ico");
        res.set("ProductName", "CraftBackup");
        res.set(
            "FileDescription",
            "One-click backup for all ArtCraft apps on GitHub",
        );
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows resources: {err}");
        }
    }
}
