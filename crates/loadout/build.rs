// the app icon in the Windows exe, for Explorer, shortcuts and the taskbar; a no-op for other targets
fn main() {
    println!("cargo:rerun-if-changed=assets/icon/loadout.ico");
    println!("cargo:rerun-if-changed=assets/icon/loadout.rc");
    embed_resource::compile("assets/icon/loadout.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
