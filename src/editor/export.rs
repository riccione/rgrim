use anyhow::Result;
use image::RgbaImage;

pub(crate) fn save_to_file(image: &RgbaImage) -> Result<String> {
    let output_dir = crate::export::get_screenshot_directory();
    std::fs::create_dir_all(output_dir)?;

    let filename = crate::export::generate_screenshot_filename();
    let path = output_dir.join(&filename);

    image.save(&path)?;
    Ok(filename)
}
