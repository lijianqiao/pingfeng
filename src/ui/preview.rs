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
