/// Libraries that only some things need, such as opening a file. Loading them on first use keeps
/// them out of the launch.
const DELAY_LOADED: [&str; 5] = [
    "bcrypt.dll",
    "ole32.dll",
    "oleaut32.dll",
    "shell32.dll",
    "winhttp.dll",
];

fn main() {
    println!("cargo:rerun-if-changed=res");
    winresource::WindowsResource::new()
        .set("ProductName", "Ariadne")
        .set("FileDescription", "Ariadne")
        .set("LegalCopyright", "MIT License")
        .set_icon_with_id("res/ariadne.ico", "1")
        .set_manifest_file("res/ariadne.manifest")
        .compile()
        .expect("could not compile the Windows resources");
    for dll in DELAY_LOADED {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
}
