//! Gives the Windows program its icon.

fn main() {
    println!("cargo:rerun-if-changed=packaging/icon.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new().set_icon("packaging/icon.ico").compile().expect("the program's icon");
}
