fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "windows" {
        let result = winres::WindowsResource::new()
            .set_icon("assets/icon.ico")
            .compile();

        match result {
            Ok(()) if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") => {
                // `resource.o` only contains a `.rsrc` section (no symbols), so
                // GNU ld does not pull it from the static archive `winres` emits.
                // Pass the object directly to guarantee the icon is linked in.
                if let Ok(out_dir) = std::env::var("OUT_DIR") {
                    println!("cargo:rustc-link-arg={}/resource.o", out_dir);
                }
            }
            Ok(()) => {}
            Err(e) => {
                eprintln!(
                    "build.rs: failed to embed icon ({}). \
                     Install mingw-w64 or build on native Windows for .exe icon.",
                    e
                );
            }
        }
    }
}
