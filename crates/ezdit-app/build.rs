//! Embeds the application icon and version metadata into `screenfast.exe` on Windows.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/screenfast.ico");

    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/screenfast.ico");
        res.set("ProductName", "ScreenFast");
        res.set("FileDescription", "ScreenFast desktop video editor");
        if let Err(error) = res.compile() {
            panic!("failed to compile Windows icon resource: {error}");
        }
    }
}
