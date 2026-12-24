fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let res = std::path::Path::new(&dir).join("assets").join("upsguard-icon.o");
    println!("cargo:rerun-if-changed={}", res.display());
    println!("cargo:rustc-link-arg-bins={}", res.display());
}
