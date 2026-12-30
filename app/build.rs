use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

    let icons_dir = manifest_dir.join("assets/icons");
    let xml_path = icons_dir.join("icons.gresource.xml");
    let actions_dir = icons_dir.join("scalable/actions");
    let target_path = out_dir.join("icons.gresource");

    println!("cargo:rerun-if-changed={}", xml_path.display());
    println!("cargo:rerun-if-changed={}", actions_dir.display());

    let mut svgs: Vec<PathBuf> = fs::read_dir(&actions_dir)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", actions_dir.display()))
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            (path.extension().and_then(|s| s.to_str()) == Some("svg")).then_some(path)
        })
        .collect();
    svgs.sort();
    for svg in &svgs {
        println!("cargo:rerun-if-changed={}", svg.display());
    }

    compile_gresources(&icons_dir, &xml_path, &target_path);

    let app_icon = "io.github._12331ms.Bilinux.svg";
    let packaging_dir = manifest_dir.join("packaging");
    println!(
        "cargo:rerun-if-changed={}",
        packaging_dir.join(app_icon).display()
    );
    let app_xml = out_dir.join("app_icon.gresource.xml");
    fs::write(&app_xml, format!(
        r#"<gresources><gresource prefix="/io/github/_12331ms/Bilinux/app-icon"><file alias="scalable/apps/{app_icon}">{app_icon}</file></gresource></gresources>"#
    )).expect("write app icon resource manifest");
    compile_gresources(
        &packaging_dir,
        &app_xml,
        &out_dir.join("app_icon.gresource"),
    );
}

fn compile_gresources(source_dir: &Path, xml_path: &Path, target_path: &Path) {
    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir")
        .arg(source_dir)
        .arg("--target")
        .arg(target_path)
        .arg(xml_path)
        .status()
        .unwrap_or_else(|e| {
            panic!(
                "failed to run `glib-compile-resources`: {e}. \
                 Install `libglib2.0-dev-bin` (Debian/Ubuntu), `glib2` (Arch), or `glib2-devel` (Fedora)."
            )
        });

    assert!(
        status.success(),
        "`glib-compile-resources` exited with {status} while compiling {}",
        xml_path.display()
    );
}
