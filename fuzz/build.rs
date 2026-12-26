fn main() {
    println!("cargo:rerun-if-env-changed=ICHOR_FUZZ_EXTERNAL_C_OBJ");
    println!("cargo:rustc-check-cfg=cfg(ichor_fuzz_external_c)");
    if std::env::var("ICHOR_FUZZ_EXTERNAL_C_OBJ").as_deref() == Ok("1") {
        println!("cargo:rustc-cfg=ichor_fuzz_external_c");
    }
}
