fn main() {
    #[cfg(windows)]
    add_windows_icon();
}

#[cfg(windows)]
fn add_windows_icon() {
    use image::{
        codecs::ico::{IcoEncoder, IcoFrame},
        ColorType,
    };

    let brand_path = "assets/windows-brand.png";
    println!("cargo:rerun-if-changed={brand_path}");
    let source = image::open(brand_path).expect("Could not load the app icon");
    let frames: Vec<_> = [16, 24, 32, 48, 64, 128, 256]
        .into_iter()
        .map(|size| {
            let frame = source.resize_exact(size, size, image::imageops::FilterType::Lanczos3);
            IcoFrame::as_png(
                frame.to_rgba8().as_raw(),
                size,
                size,
                ColorType::Rgba8.into(),
            )
            .expect("Could not encode the app icon")
        })
        .collect();
    let ico_path = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("psst.ico");
    IcoEncoder::new(std::fs::File::create(&ico_path).expect("Could not create the app icon"))
        .encode_images(&frames)
        .expect("Could not write the app icon");
    let mut res = winres::WindowsResource::new();
    res.set_manifest(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#);
    res.set_icon(ico_path.to_str().expect("Invalid icon path"));
    res.set("ProductName", "SpotiShit");
    res.set("FileDescription", "SpotiShit");
    res.set("OriginalFilename", "SpotiShit.exe");
    res.set("InternalName", "SpotiShit");
    res.compile().expect("Could not attach exe icon");
    // winres 0.1 puts the GNU resources in an archive. Since resource objects
    // export no referenced symbols, the linker only keeps the explicit object.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        println!(
            "cargo:rustc-link-arg={}",
            ico_path.with_file_name("resource.o").display()
        );
    }
}
