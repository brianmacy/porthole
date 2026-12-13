//! macOS refuses window server connections before login unless the binary has this empty section.
//! Without it, capture still works at the login page but posted input goes nowhere.
fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!(
        "cargo::rustc-link-arg-bins=-Wl,-sectcreate,__CGPreLoginApp,__cgpreloginapp,/dev/null"
    );
}
