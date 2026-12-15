//! 把 assets/pingfeng.manifest 嵌进 exe（DPI 感知、普通权限）。
//! MSVC 直接交给链接器，不需要 rc.exe；GNU 工具链暂不嵌入（程序启动时也会自己设 DPI）。
//! 图标和版本信息留到 v0.2 做托盘时再加。

fn main() {
    println!("cargo:rerun-if-changed=assets/pingfeng.manifest");
    println!("cargo:rerun-if-changed=build.rs");

    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os != "windows" {
        return;
    }
    if env == "msvc" {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let manifest = std::path::Path::new(&dir).join("assets").join("pingfeng.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
        // manifest 里已经写了 trustInfo，关掉链接器自动生成的那份，避免重复
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
    } else {
        println!("cargo:warning=非 MSVC 工具链，未嵌入 manifest");
    }
}
