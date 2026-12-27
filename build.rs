fn main() {
    #[cfg(target_os = "windows")]
    {
        let png_path = std::path::Path::new("assets/logo.png");
        let out_dir = std::path::PathBuf::from(
            std::env::var_os("OUT_DIR").expect("Cargo did not provide OUT_DIR"),
        );
        let ico_path = out_dir.join("polterdesk.ico");
        let rc_path = out_dir.join("polterdesk.rc");

        generate_ico(png_path, &ico_path).expect("Failed to generate application icon");

        let rc_content = format!(
            "1 ICON \"{}\"\n",
            ico_path.to_string_lossy().replace('\\', "\\\\")
        );
        std::fs::write(&rc_path, rc_content).expect("Failed to write application resource script");

        // Compile and link the resource into the binary (not the lib)
        let _ = embed_resource::compile_for(&rc_path, ["polterdesk"], embed_resource::NONE);

        println!("cargo::rerun-if-changed={}", png_path.display());
    }
}

#[cfg(target_os = "windows")]
fn generate_ico(
    png_path: &std::path::Path,
    ico_path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use image::imageops::FilterType;
    use std::io::BufWriter;

    let img = image::open(png_path)?;
    let sizes: &[u32] = &[16, 32, 48, 256];

    let file = std::fs::File::create(ico_path)?;
    let mut writer = BufWriter::new(file);

    let mut encoder = ico::IconDir::new(ico::ResourceType::Icon);
    for &size in sizes {
        let resized = img.resize_exact(size, size, FilterType::Lanczos3);
        let rgba = resized.to_rgba8();
        let icon_image = ico::IconImage::from_rgba_data(size, size, rgba.as_raw().to_vec());
        encoder.add_entry(ico::IconDirEntry::encode(&icon_image)?);
    }
    encoder.write(&mut writer)?;

    Ok(())
}
