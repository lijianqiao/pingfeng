//! 界面的离屏预览和真窗口试跑（只在测试里编译，都要手动跑）。
//!
//! - `cargo test ui_preview -- --ignored`：把 S2 / 右键菜单 / S3 各页 / S4 / S6 / 窗口选择框
//!   离屏画成 PNG（target\ui-preview\），对照原型看。
//! - `PINGFENG_LIVE=settings cargo test ui_live_windows -- --ignored`：真窗口看 S2 / 右键菜单 / S3 / S6 /
//!   窗口选择框（PINGFENG_LIVE 选 popup、menu、settings、onboarding、picker）。

use windows::Win32::Graphics::Imaging::{
    GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, STGM_CREATE, STGM_WRITE};
use windows::Win32::UI::Shell::SHCreateStreamOnFileW;
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
use windows::core::Result;

use super::gfx::{self, Gfx, R};
use super::{menu, onboarding, picker, popup, settings, settings_pages, toast, widgets};
use crate::core::Snapshot;
use crate::core::machine::Mode;
use crate::store::config::{Config, CustomApp, SwitchTo};
use crate::store::rules::Rules;
use crate::win;

fn save_png(g: &Gfx, path: &str, w: u32, h: u32, px: &[u8]) -> Result<()> {
    unsafe {
        let stream = SHCreateStreamOnFileW(&windows::core::HSTRING::from(path), (STGM_CREATE | STGM_WRITE).0)?;
        let enc = g.wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.unwrap();
        frame.Initialize(None)?;
        frame.SetSize(w, h)?;
        let mut fmt = GUID_WICPixelFormat32bppPBGRA;
        frame.SetPixelFormat(&mut fmt)?;
        frame.WritePixels(h, w * 4, px)?;
        frame.Commit()?;
        enc.Commit()?;
    }
    Ok(())
}

fn snap(mode: Mode, protecting: bool) -> Snapshot {
    let sharing = matches!(mode, Mode::Warning | Mode::Sharing | Mode::Unguarded);
    Snapshot { mode, protecting, sharing, locked: sharing && protecting }
}

#[test]
#[ignore]
fn ui_preview() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let g = Gfx::new(false).unwrap();
    std::fs::create_dir_all("target/ui-preview").unwrap();

    // S4 屏幕提示（只剩窗口找回）
    for (i, (title, text)) in [("已找回", "2 个窗口 · 1 路声音"), ("窗口找回", "没有要找回的窗口")].iter().enumerate()
    {
        let c = toast::layout(&g, title, text).unwrap();
        let (side, top, bottom) = gfx::SHADOW_TOAST.margins();
        let (w, h, px) = gfx::offscreen(&g, toast::WIDTH + 2.0 * side, top + c.h + bottom, 192.0, |dc| {
            unsafe { dc.Clear(Some(&gfx::rgb(0xDDE4EA))) };
            toast::paint(dc, &g, &c, R::new(side, top, toast::WIDTH, c.h));
        })
        .unwrap();
        save_png(&g, &format!("target/ui-preview/toast-{i}.png"), w, h, &px).unwrap();
    }

    // S2 托盘弹窗
    let cfg = Config::default();
    let pop_cases = [
        ("popup-idle", snap(Mode::Idle, false)),
        ("popup-cleared", snap(Mode::Manual, true)),
        ("popup-sharing", snap(Mode::Sharing, true)),
        ("popup-game", snap(Mode::Game, false)),
    ];
    for (name, s) in &pop_cases {
        let (side, top, bottom) = gfx::SHADOW_POPUP.margins();
        let (w, h, px) = gfx::offscreen(&g, popup::WIDTH + 2.0 * side, top + popup::HEIGHT + bottom, 192.0, |dc| {
            unsafe { dc.Clear(Some(&gfx::rgb(0xDDE4EA))) };
            popup::paint_preview(dc, &g, s, &cfg, R::new(side, top, popup::WIDTH, popup::HEIGHT));
        })
        .unwrap();
        save_png(&g, &format!("target/ui-preview/{name}.png"), w, h, &px).unwrap();
    }

    // 托盘右键小菜单（平时 / 游戏模式）
    for (name, flags) in
        [("menu", menu::Flags::default()), ("menu-game", menu::Flags { game: true, ..Default::default() })]
    {
        let (side, top, bottom) = gfx::SHADOW_MENU.margins();
        let (w, h, px) = gfx::offscreen(&g, menu::WIDTH + 2.0 * side, top + menu::HEIGHT + bottom, 192.0, |dc| {
            unsafe { dc.Clear(Some(&gfx::rgb(0xDDE4EA))) };
            menu::paint_preview(dc, &g, flags, Some(2), R::new(side, top, menu::WIDTH, menu::HEIGHT));
        })
        .unwrap();
        save_png(&g, &format!("target/ui-preview/{name}.png"), w, h, &px).unwrap();
    }

    // S3 设置窗 5 页
    let base_rules = Rules::builtin();
    let mut s3_cfg = cfg.clone();
    s3_cfg.custom_apps.push(CustomApp {
        name: "记事本".into(),
        exe: "notepad.exe".into(),
        enabled: true,
        path: r"C:\Windows\System32\notepad.exe".into(),
        family: true,
    });
    s3_cfg.keywords = vec!["招聘".into(), "工资".into()];
    s3_cfg.triggers.middle_double = true;
    s3_cfg.switch_to = Some(SwitchTo {
        name: "资源管理器".into(),
        exe: "explorer.exe".into(),
        path: r"C:\Windows\explorer.exe".into(),
    });
    let app_icons = settings::load_app_icons(&g, &base_rules, &s3_cfg, 64);
    let preview = settings_pages::KwPreview { title: "2027 校园招聘 - 某某公司".into(), hide: true };
    let s3_tabs = [
        ("settings-home", settings_pages::Tab::Home, false),
        ("settings-black", settings_pages::Tab::Blacklist, false),
        ("settings-black-add", settings_pages::Tab::Blacklist, true),
        ("settings-kw", settings_pages::Tab::Keywords, false),
        ("settings-trig", settings_pages::Tab::Triggers, false),
        ("settings-trig-2", settings_pages::Tab::Triggers, false),
        ("settings-about", settings_pages::Tab::About, false),
    ];
    let idle = snap(Mode::Idle, false);
    for (name, tab, add_open) in s3_tabs {
        let mut toggles = widgets::ToggleAnims::default();
        let mut scroll = widgets::ScrollView::default();
        if name == "settings-trig-2" {
            scroll.offset = 380.0;
        }
        let elev = vec!["custom:notepad.exe".to_string()];
        let (w, h, px) = gfx::offscreen(&g, settings_pages::WIN_W, settings_pages::WIN_H, 192.0, |dc| {
            let mut v = settings_pages::View {
                tab,
                snap: &idle,
                config: &s3_cfg,
                base_rules: &base_rules,
                app_icons: &app_icons,
                toggles: &mut toggles,
                scroll: &mut scroll,
                hover: None,
                kw_editing: false,
                add_open,
                blacklist_err: None,
                kw_preview: Some(&preview),
                elevated: if name == "settings-black" { &elev } else { &[] },
                toast_senders: &[],
                recording: false,
                hotkey_err: None,
                licenses_open: false,
                mica: false,
                now: 0,
            };
            settings_pages::paint_window(dc, &g, &mut v);
        })
        .unwrap();
        save_png(&g, &format!("target/ui-preview/{name}.png"), w, h, &px).unwrap();
    }

    // 窗口选择框（用现在真实打开的窗口）
    for (name, purpose) in [("picker-add", picker::Purpose::AddApp), ("picker-switch", picker::Purpose::SwitchTo)] {
        let items = picker::open_windows(&base_rules);
        let icons_map = picker::load_icons(&g, &items, 56);
        let mut scroll = widgets::ScrollView::default();
        let (w, h, px) = gfx::offscreen(&g, picker::WIN_W, picker::WIN_H, 192.0, |dc| {
            picker::paint(dc, &g, purpose, &items, &icons_map, &mut scroll, None);
        })
        .unwrap();
        save_png(&g, &format!("target/ui-preview/{name}.png"), w, h, &px).unwrap();
    }

    // S6 首次引导 3 步
    for (name, step, trial) in [
        ("onboarding-1", 0usize, onboarding::Trial::Waiting),
        ("onboarding-2", 1usize, onboarding::Trial::Waiting),
        ("onboarding-3", 2usize, onboarding::Trial::Cleared),
    ] {
        let mut toggles = widgets::ToggleAnims::default();
        let mut scroll = widgets::ScrollView::default();
        let (w, h, px) = gfx::offscreen(&g, onboarding::WIN_W, onboarding::WIN_H, 192.0, |dc| {
            let mut v = onboarding::View {
                step,
                trial,
                config: &cfg,
                base_rules: &base_rules,
                app_icons: &app_icons,
                toggles: &mut toggles,
                scroll: &mut scroll,
                hover: None,
                mica: false,
                now: 0,
            };
            onboarding::paint_window(dc, &g, &mut v);
        })
        .unwrap();
        save_png(&g, &format!("target/ui-preview/{name}.png"), w, h, &px).unwrap();
    }
}

#[test]
#[ignore]
fn ui_live_windows() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let s = snap(Mode::Idle, false);
    let which = std::env::var("PINGFENG_LIVE").unwrap_or_else(|_| "settings".into());
    match which.as_str() {
        "popup" => popup::toggle(s.clone(), Config::default()),
        "menu" => menu::show(&s),
        "onboarding" => onboarding::open(Config::default(), Rules::builtin()),
        "toast" => toast::show("已找回", "2 个窗口 · 1 路声音"),
        _ => settings::open(s.clone(), Config::default(), Rules::builtin()),
    }
    let secs: u64 = std::env::var("PINGFENG_LIVE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
    let end = win::now_ms() + secs * 1000;
    let mut msg = MSG::default();
    while win::now_ms() < end {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    popup::close();
    menu::close();
    settings::close();
    onboarding::close_silent();
    toast::close();
}

/// 界面一帧要多久（设置窗概览页离屏重画 50 次取平均，打磨方案 P7 的基准）。
/// cargo test ui_frame_bench -- --ignored --nocapture
#[test]
#[ignore]
fn ui_frame_bench() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let g = Gfx::new(false).unwrap();
    let base_rules = Rules::builtin();
    let cfg = Config::default();
    let app_icons = settings::load_app_icons(&g, &base_rules, &cfg, 64);
    let idle = snap(Mode::Idle, false);
    let mut toggles = widgets::ToggleAnims::default();
    let mut scroll = widgets::ScrollView::default();
    let mut paint = |dc: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext| {
        let mut v = settings_pages::View {
            tab: settings_pages::Tab::Home,
            snap: &idle,
            config: &cfg,
            base_rules: &base_rules,
            app_icons: &app_icons,
            toggles: &mut toggles,
            scroll: &mut scroll,
            hover: None,
            kw_editing: false,
            add_open: false,
            blacklist_err: None,
            kw_preview: None,
            elevated: &[],
            toast_senders: &[],
            recording: false,
            hotkey_err: None,
            licenses_open: false,
            mica: false,
            now: 0,
        };
        settings_pages::paint_window(dc, &g, &mut v);
    };
    gfx::offscreen(&g, settings_pages::WIN_W, settings_pages::WIN_H, 96.0, &mut paint).unwrap();
    let t = std::time::Instant::now();
    for _ in 0..50 {
        gfx::offscreen(&g, settings_pages::WIN_W, settings_pages::WIN_H, 96.0, &mut paint).unwrap();
    }
    println!("设置窗概览页一帧：{:.2} ms", t.elapsed().as_secs_f64() * 1000.0 / 50.0);
}

/// 局部重画对不对（打磨方案 P7）：先整页画「不悬停」，再只在新旧悬停区域的外接矩形里画「悬停在 T」，
/// 结果必须和整页画「悬停在 T」逐像素一样。概览、隐藏名单、触发方式三页的每个命中目标都试一遍。
/// cargo test partial_redraw_matches_full -- --ignored --nocapture
#[test]
#[ignore]
fn partial_redraw_matches_full() {
    use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
    use windows::Win32::Graphics::Direct2D::{
        D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        D2D1_RENDER_TARGET_USAGE_NONE, ID2D1DeviceContext,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Imaging::WICBitmapCacheOnLoad;
    use windows::core::Interface;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let g = Gfx::new(false).unwrap();
    let base_rules = Rules::builtin();
    let cfg = Config::default();
    let app_icons = settings::load_app_icons(&g, &base_rules, &cfg, 64);
    let idle = snap(Mode::Idle, false);
    let dpi = 144.0;
    let k = dpi / 96.0;
    let (pw, ph) = ((settings_pages::WIN_W * k).ceil() as u32, (settings_pages::WIN_H * k).ceil() as u32);
    // 在同一张位图上连续画（模拟 RETAIN_CONTENTS）
    let draw = |bmp: &windows::Win32::Graphics::Imaging::IWICBitmap,
                tab,
                hover: Option<settings_pages::HitTarget>,
                clip: Option<R>|
     -> Vec<(R, settings_pages::HitTarget)> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let mut toggles = widgets::ToggleAnims::default();
        let mut scroll = widgets::ScrollView::default();
        unsafe {
            let rt = g.d2d.CreateWicBitmapRenderTarget(bmp, &props).unwrap();
            let dc: ID2D1DeviceContext = rt.cast().unwrap();
            dc.BeginDraw();
            gfx::begin(&dc, dpi);
            let mut v = settings_pages::View {
                tab,
                snap: &idle,
                config: &cfg,
                base_rules: &base_rules,
                app_icons: &app_icons,
                toggles: &mut toggles,
                scroll: &mut scroll,
                hover,
                kw_editing: false,
                add_open: false,
                blacklist_err: None,
                kw_preview: None,
                elevated: &[],
                toast_senders: &[],
                recording: false,
                hotkey_err: None,
                licenses_open: false,
                mica: false,
                now: 0,
            };
            let mut hits = Vec::new();
            match clip {
                Some(c) => gfx::with_rect_clip(&dc, c, || hits = settings_pages::paint_window(&dc, &g, &mut v).hits),
                None => hits = settings_pages::paint_window(&dc, &g, &mut v).hits,
            }
            dc.EndDraw(None, None).unwrap();
            hits
        }
    };
    let pixels = |bmp: &windows::Win32::Graphics::Imaging::IWICBitmap| {
        let mut buf = vec![0u8; (pw * ph * 4) as usize];
        unsafe { bmp.CopyPixels(std::ptr::null(), pw * 4, &mut buf).unwrap() };
        buf
    };
    let new_bmp =
        || unsafe { g.wic.CreateBitmap(pw, ph, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).unwrap() };
    let mut checked = 0;
    for tab in [settings_pages::Tab::Home, settings_pages::Tab::Blacklist, settings_pages::Tab::Triggers] {
        let probe = new_bmp();
        let hits = draw(&probe, tab, None, None);
        let mut targets: Vec<settings_pages::HitTarget> = Vec::new();
        for (_, t) in &hits {
            if !targets.contains(t) {
                targets.push(t.clone());
            }
        }
        for t in targets {
            let partial = new_bmp();
            draw(&partial, tab, None, None);
            let rects = settings::hover_rects(&hits, [None, Some(&t)]);
            // Windows 把几块失效区域合成一个更新区域，rcPaint 是它的外接矩形（按物理像素取整）
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for r in &rects {
                x0 = x0.min((r.x * k).floor());
                y0 = y0.min((r.y * k).floor());
                x1 = x1.max((r.right() * k).ceil());
                y1 = y1.max((r.bottom() * k).ceil());
            }
            let clip = R::new(x0 / k, y0 / k, (x1 - x0) / k, (y1 - y0) / k);
            draw(&partial, tab, Some(t.clone()), Some(clip));
            let full = new_bmp();
            draw(&full, tab, Some(t.clone()), None);
            assert!(pixels(&partial) == pixels(&full), "{tab:?} 悬停在 {t:?} 时局部重画和整页重画不一样");
            checked += 1;
        }
    }
    println!("局部重画核对了 {checked} 个悬停目标，全部和整页重画一致");
}
