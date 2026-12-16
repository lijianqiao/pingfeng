//! 把 assets/pingfeng.manifest 嵌进 exe（DPI 感知、普通权限），MSVC 直接交给链接器；
//! 再用 embed-resource 把 assets/pingfeng.rc（exe 图标 pingfeng.ico）编进去。
//! GNU 工具链暂不嵌入（程序启动时也会自己设 DPI）。

fn main() {
    println!("cargo:rerun-if-changed=assets/pingfeng.manifest");
    println!("cargo:rerun-if-changed=assets/pingfeng.rc");
    println!("cargo:rerun-if-changed=assets/pingfeng.ico");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");

    let (year, month) = build_ym();
    println!("cargo:rustc-env=PINGFENG_BUILD_YM={year:04}.{month:02}");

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
        embed_resource::compile("assets/pingfeng.rc", embed_resource::NONE).manifest_optional().unwrap();
    } else {
        println!("cargo:warning=非 MSVC 工具链，未嵌入 manifest");
    }
}

/// 不引入时间库，用 Unix 时间戳算当前年月（按东八区）。
fn build_ym() -> (i32, u32) {
    let secs =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = (secs + 8 * 3600).div_euclid(86_400);
    // Howard Hinnant 公历换算算法
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year as i32, m as u32)
}
