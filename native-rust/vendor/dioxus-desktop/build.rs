fn main() {
    if std::env::var("CARGO_CFG_WINDOWS").is_ok()
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu")
        && !cfg!(feature = "gnu")
    {
        println!("cargo:warning=GNU windows targets have some limitations within Wry. Using the MSVC windows toolchain is recommended.");
    }

    // The published crate already contains the matching JavaScript. Building
    // this application must never invoke Bun or mutate vendored sources.
    println!("cargo:rerun-if-changed=src/js/native_eval.js");
    println!("cargo:rerun-if-changed=src/ts/native_eval.ts");
    assert!(
        !include_str!("src/js/native_eval.js").is_empty(),
        "The published native_eval.js binding must be present"
    );
}
