//! Live acceptance check against a known shared file and an unshared file.
//! Usage: cargo run -p winfinder-app --example cloud_status -- SHARED_FILE PRIVATE_FILE OUTPUT.png
use std::path::{Path, PathBuf};

fn main() {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    assert_eq!(
        args.len(),
        3,
        "expected shared file, private file, and output PNG"
    );
    let mut canvas = image::RgbaImage::from_pixel(240, 80, image::Rgba([255, 255, 255, 255]));
    for (row, path) in args[..2].iter().enumerate() {
        let mut entry = winfinder_core::list_dir(path.parent().unwrap())
            .unwrap()
            .into_iter()
            .find(|entry| entry.path == *path)
            .expect("file must exist in its parent folder");
        winfinder_core::enrich_one_drive_status(std::slice::from_mut(&mut entry), || false);
        println!(
            "row={row} shared={} icons={:?}",
            entry.one_drive_shared, entry.one_drive_icons
        );
        assert_eq!(
            entry.one_drive_shared,
            row == 0,
            "sharing must match Explorer"
        );
        assert_eq!(entry.one_drive_icons.len(), if row == 0 { 2 } else { 1 });
        for (column, reference) in entry.one_drive_icons.iter().enumerate() {
            let (rgba, width, height) = winfinder_shell::status_icon(reference, 32)
                .expect("Explorer icon resource must be readable");
            assert!(rgba.chunks_exact(4).any(|pixel| pixel[3] != 0));
            let icon = image::RgbaImage::from_raw(width, height, rgba).unwrap();
            image::imageops::overlay(
                &mut canvas,
                &icon,
                12 + column as i64 * 36,
                row as i64 * 40 + 4,
            );
        }
    }
    canvas.save(Path::new(&args[2])).unwrap();
}
