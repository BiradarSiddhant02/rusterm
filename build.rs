use image::{
    ExtendedColorType,
    codecs::ico::{IcoEncoder, IcoFrame},
    imageops::FilterType,
};
use std::{env, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=rusterm_logo.png");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let logo = image::open("rusterm_logo.png")?;
    let mut frames = Vec::new();
    for size in [16, 20, 24, 32, 40, 48, 64, 96, 128, 256] {
        let rgba = logo
            .resize_exact(size, size, FilterType::Lanczos3)
            .into_rgba8();
        if size == 64 {
            rgba.save(out.join("window-icon.png"))?;
        }
        frames.push(IcoFrame::as_png(
            &rgba,
            size,
            size,
            ExtendedColorType::Rgba8,
        )?);
    }
    let icon = out.join("rusterm_logo.ico");
    IcoEncoder::new(fs::File::create(&icon)?).encode_images(&frames)?;

    if env::var("CARGO_CFG_TARGET_OS")? == "windows" {
        let resource = out.join("rusterm.rc");
        let path = icon.to_string_lossy().replace('\\', "/");
        fs::write(&resource, format!("1 ICON \"{path}\"\n"))?;
        embed_resource::compile(resource, embed_resource::NONE).manifest_required()?;
    }
    Ok(())
}
