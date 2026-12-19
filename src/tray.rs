//! System tray icon and context menu.

use tray_icon::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const SIZE: u32 = 32;

/// Draws the tray icon in memory: a filled circle with a white "play" triangle.
/// Red when hotkeys are active, grey when paused. No external files needed.
pub fn make_icon(active: bool) -> Icon {
    let (r, g, b) = if active { (0xE5, 0x39, 0x35) } else { (0x75, 0x75, 0x75) };
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    let c = (SIZE as f32 - 1.0) / 2.0;
    let radius = SIZE as f32 / 2.0 - 0.5;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (fx, fy) = (x as f32, y as f32);
            let dist = ((fx - c).powi(2) + (fy - c).powi(2)).sqrt();
            // Anti-aliased edge.
            let alpha = (radius - dist + 0.5).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }
            // Play triangle: left edge at x=12, tip at x=23, vertical span 9..23.
            let in_triangle = {
                let t = (fx - 12.0) / 11.0;
                (0.0..=1.0).contains(&t) && (fy - c).abs() <= 7.0 * (1.0 - t)
            };
            let px = &mut rgba[((y * SIZE + x) * 4) as usize..][..4];
            let (pr, pg, pb) = if in_triangle { (0xFF, 0xFF, 0xFF) } else { (r, g, b) };
            px.copy_from_slice(&[pr, pg, pb, (alpha * 255.0) as u8]);
        }
    }
    Icon::from_rgba(rgba, SIZE, SIZE).expect("icon buffer has the right size")
}

pub struct Tray {
    _icon: TrayIcon,
    menu_status: MenuItem,
    pub pause: CheckMenuItem,
    pub hotkeys: MenuItem,
    pub open_config: MenuItem,
    pub reload: MenuItem,
    pub autostart: CheckMenuItem,
    pub open_logs: MenuItem,
    pub quit: MenuItem,
}

impl Tray {
    pub fn new(autostart: bool) -> Result<Self, String> {
        let menu_status = MenuItem::new("NoTab - Active", false, None);
        let pause = CheckMenuItem::new("Pause hotkeys", true, false, None);
        let hotkeys = MenuItem::new("Edit hotkeys...", true, None);
        let open_config = MenuItem::new("Open configuration", true, None);
        let reload = MenuItem::new("Reload configuration", true, None);
        let autostart = CheckMenuItem::new("Start with Windows", true, autostart, None);
        let open_logs = MenuItem::new("Open logs", true, None);
        let quit = MenuItem::new("Quit", true, None);

        let menu = Menu::new();
        menu.append_items(&[
            &menu_status,
            &PredefinedMenuItem::separator(),
            &pause,
            &hotkeys,
            &open_config,
            &reload,
            &autostart,
            &open_logs,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|e| format!("tray menu: {e}"))?;

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("NoTab")
            .with_menu_on_left_click(false)
            .with_icon(make_icon(true))
            .build()
            .map_err(|e| format!("tray icon: {e}"))?;

        Ok(Self { _icon: icon, menu_status, pause, hotkeys, open_config, reload, autostart, open_logs, quit })
    }

    /// Updates the status line, tooltip and icon colour.
    pub fn set_status(&self, active: bool, detail: &str) {
        let state = if active { "Active" } else { "Paused" };
        let text = if detail.is_empty() { format!("NoTab - {state}") } else { format!("NoTab - {state} ({detail})") };
        self.menu_status.set_text(&text);
        let _ = self._icon.set_tooltip(Some(&text));
        let _ = self._icon.set_icon(Some(make_icon(active)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_build_for_both_states() {
        let _ = make_icon(true);
        let _ = make_icon(false);
    }
}
