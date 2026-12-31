//! Shared HWND/WIC tray-v2 painting over the exact input/hit-test scene.
use crate::{
    Rect, v2,
    v2_colors::{Palette, Rgb},
    v2_geometry as g,
    v2_text::{Align, Face, Style, Text, Wrap},
};
use std::{collections::BTreeSet, time::SystemTime};
use windows::{
    Win32::Graphics::{
        Direct2D::{
            Common::{D2D_RECT_F, D2D1_COLOR_F},
            D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ROUNDED_RECT, ID2D1RenderTarget,
        },
        DirectWrite::{DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD},
    },
    core::Result,
};

pub struct Renderer {
    pub(crate) text: Text,
    palette: Palette,
}
pub struct Tooltip {
    pub rect: Rect,
    pub text: String,
}
pub struct RenderOptions<'a> {
    pub version: &'a str,
    pub now: SystemTime,
    pub hover: Option<&'a g::Target>,
    pub pressed: Option<&'a g::Target>,
    pub focus: Option<&'a g::Target>,
    pub core_note: Option<&'a str>,
    pub last_success: Option<SystemTime>,
    pub errors: &'a BTreeSet<String>,
    pub tooltip: Option<&'a Tooltip>,
    pub draw_window_border: bool,
}

fn bounds(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}
fn rgb(c: Rgb, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.0 as f32 / 255.,
        g: c.1 as f32 / 255.,
        b: c.2 as f32 / 255.,
        a: alpha,
    }
}
fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
fn style(size: f32, bold: bool, line_height: f32) -> Style {
    Style {
        face: Face::Text,
        size,
        weight: if bold {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        },
        line_height,
        align: Align::Leading,
        wrap: Wrap::SingleLine,
    }
}
fn account<'a>(view: &'a v2::View, id: &str) -> Option<&'a v2::AccountRow> {
    view.sections
        .iter()
        .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
        .find(|r| r.raw.id == id)
}

impl Renderer {
    /// Release the old target domain before creating its replacement.
    pub fn clear_target_resources(&self) {
        self.text.clear_target_resources();
    }

    /// Diagnostic counters for the actual flyout renderer; preserves its caches.
    #[cfg(feature = "testkit")]
    pub fn begin_flyout_phase_stats(&self) {
        self.text.set_phase_stats_enabled(true);
        self.text.reset_phase_stats();
    }

    #[cfg(feature = "testkit")]
    pub fn flyout_phase_stats(&self) -> crate::v2_text::TextPhaseStats {
        self.text.phase_stats()
    }

    pub(crate) fn line(
        &self,
        target: &ID2D1RenderTarget,
        from: [f32; 2],
        to: [f32; 2],
        color: Rgb,
        width: f32,
        alpha: f32,
    ) -> Result<()> {
        let brush = self.text.solid_brush(target, rgb(color, alpha))?;
        unsafe {
            target.DrawLine(
                windows_numerics::Vector2 {
                    X: from[0],
                    Y: from[1],
                },
                windows_numerics::Vector2 { X: to[0], Y: to[1] },
                &brush,
                width,
                None,
            );
        }
        Ok(())
    }

    pub fn new(dark: bool) -> Result<Self> {
        Ok(Self {
            text: Text::new()?,
            palette: Palette::new(dark),
        })
    }
    fn width(&self, text: &str, size: u8, bold: bool) -> Result<f32> {
        Ok(self
            .text
            .measure(
                text,
                bounds(r(0., 0., 65536., 32.)),
                style(size as f32, bold, 32.),
            )?
            .natural_width)
    }
    // Keep R5's Korean keep-all layout; split only overlong tokens such as paths
    // using the same DirectWrite font metrics. This keeps every identity byte
    // readable through vertical scrolling instead of silently ellipsizing it.
    fn takeover_wrap(&self, text: &str) -> Result<String> {
        self.wrap_tokens(text, 13, false)
    }
    fn wrap_tokens(&self, text: &str, size: u8, bold: bool) -> Result<String> {
        let mut out = String::new();
        for (index, paragraph) in text.split('\n').enumerate() {
            if index > 0 {
                out.push('\n');
            }
            for token in paragraph.split_inclusive(' ') {
                if self.width(token, size, bold)? <= 288. {
                    out.push_str(token);
                    continue;
                }
                let mut chunk = String::new();
                for c in token.chars() {
                    let candidate = format!("{chunk}{c}");
                    if !chunk.is_empty() && self.width(&candidate, size, bold)? > 288. {
                        out.push_str(&chunk);
                        out.push('\n');
                        chunk.clear();
                    }
                    chunk.push(c);
                }
                out.push_str(&chunk);
            }
        }
        Ok(out)
    }
    pub fn measure(&self, view: &v2::View, p: &mut g::Presentation) -> Result<()> {
        if let g::Overlay::TakeoverCard { body, .. }
        | g::Overlay::ResetCredits { body, .. }
        | g::Overlay::ResetCreditStatus { body, .. } = &p.overlay
        {
            let mut s = style(13., false, 20.);
            s.wrap = Wrap::KeepAll;
            p.credits_body_lines = self
                .text
                .measure(
                    &self.takeover_wrap(body)?,
                    bounds(r(0., 0., 288., 65536.)),
                    s,
                )?
                .total_lines
                .max(1);
        }
        if let g::Overlay::ResetCreditChoices { rows, .. } = &p.overlay {
            for row in rows {
                let mut s = style(12., false, 16.);
                s.wrap = Wrap::KeepAll;
                let detail = &row.detail;
                let lines = self
                    .text
                    .measure(
                        &self.wrap_tokens(detail, 12, false)?,
                        bounds(r(0., 0., 294., 65536.)),
                        s,
                    )?
                    .total_lines;
                p.subtitle_lines.insert(detail.clone(), lines.max(1));
            }
        }
        for summary in &view.summaries {
            let status = g::summary_status(summary);
            let alert = g::summary_alert(summary);
            for (text, size) in [
                (summary.provider_label.as_str(), 13),
                (status.as_str(), 12),
                (alert.as_deref().unwrap_or(""), 12),
            ] {
                p.text_widths
                    .insert(g::text_key(text, size, true), self.width(text, size, true)?);
            }
            if summary.flyout_forecast.is_empty() {
                continue;
            }
            let mut s = style(12., false, 16.);
            s.wrap = Wrap::KeepAll;
            let lines = self
                .text
                .measure(
                    &summary.flyout_forecast,
                    bounds(r(0., 0., g::GOAL_TEXT_WIDTH, 65536.)),
                    s,
                )?
                .total_lines;
            p.subtitle_lines
                .insert(summary.flyout_forecast.clone(), lines.max(1));
        }
        for row in view
            .sections
            .iter()
            .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
        {
            // The menu can open a paid-credit confirmation even for a compact
            // account. Its consent text must be measured before list-only work.
            if let Some(confirm) = &row.menu.credits_enable_confirmation {
                let mut s = style(13., false, 20.);
                s.wrap = Wrap::KeepAll;
                let count = self
                    .text
                    .measure(&confirm.body, bounds(r(0., 0., 288., 4096.)), s)?
                    .total_lines;
                if matches!(&p.overlay,g::Overlay::CreditsConfirm(id) if id==&row.raw.id) {
                    p.credits_body_lines = count;
                }
            }
            if row.excluded_reason.is_some() {
                for (text, size) in [
                    (row.name.as_str(), 13),
                    (row.plan.as_deref().unwrap_or(""), 12),
                    (v2::compact_reason(row), 12),
                ] {
                    p.text_widths.insert(
                        g::text_key(text, size, false),
                        self.width(text, size, false)?,
                    );
                }
                continue;
            }
            // 한 줄과 글자 위 배치에서 모두 같은 날짜와 퍼센트 글꼴을 잰다.
            if let Some(usage) = &row.usage {
                for line in &usage.lines {
                    let rest = g::remaining_text(&line.window);
                    let reset = g::reset_time(row, &line.window);
                    for (text, bold) in [
                        (line.window.label.as_str(), false),
                        (rest.as_str(), true),
                        (reset.as_deref().unwrap_or(""), false),
                    ] {
                        p.text_widths
                            .insert(g::text_key(text, 12, bold), self.width(text, 12, bold)?);
                    }
                }
            }
            for line in g::row_notes(row) {
                let mut s = style(12., false, 16.);
                s.wrap = Wrap::KeepAll;
                let lines = self
                    .text
                    .measure(line, bounds(r(0., 0., 328., 65536.)), s)?
                    .total_lines;
                p.subtitle_lines.insert(line.clone(), lines.max(1));
            }
            if let Some(text) = g::visible_inventory(row) {
                let mut s = style(12., false, 16.);
                s.wrap = Wrap::KeepAll;
                let lines = self
                    .text
                    .measure(text, bounds(r(0., 0., 328., 65536.)), s)?
                    .total_lines;
                p.subtitle_lines.insert(text.to_owned(), lines.max(1));
            }
            if let Some(note) = &row.outside_note {
                let mut s = style(12., false, 16.);
                s.wrap = Wrap::KeepAll;
                let lines = self
                    .text
                    .measure(note, bounds(r(0., 0., 328., 65536.)), s)?
                    .total_lines;
                p.subtitle_lines.insert(note.clone(), lines.max(1));
            }
            if let Some(line) = g::visible_forecast(row) {
                let mut s = style(12., row.forecast_warning, 16.);
                s.wrap = Wrap::KeepAll;
                let lines = self
                    .text
                    .measure(line, bounds(r(0., 0., 328., 65536.)), s)?
                    .total_lines;
                p.subtitle_lines.insert(line.to_owned(), lines.max(1));
            }
            p.text_widths.insert(
                g::text_key(&row.name, 15, true),
                self.width(&row.name, 15, true)?,
            );
            let mut labels = vec![row.name.as_str()];
            if let Some(plan) = &row.plan {
                labels.push(plan);
            }
            if let Some(chip) = &row.chip {
                labels.push(&chip.text);
            }
            if let Some(action) = &row.action {
                labels.push(action.label);
            }
            for text in labels {
                for (size, bold) in [(12, false), (12, true), (13, false), (13, true)] {
                    p.text_widths
                        .insert(g::text_key(text, size, bold), self.width(text, size, bold)?);
                }
            }
        }
        for text in [
            crate::i18n::static_text("계정 켜기"),
            crate::i18n::static_text("다시 로그인"),
            crate::i18n::static_text("크레딧으로 계속"),
            crate::i18n::static_text("크레딧 사용 끄기"),
            crate::i18n::static_text("로그 열기"),
            crate::i18n::static_text("계정 추가"),
        ] {
            for bold in [false, true] {
                p.text_widths
                    .insert(g::text_key(text, 12, bold), self.width(text, 12, bold)?);
            }
        }
        Ok(())
    }
    pub(crate) fn fill(
        &self,
        target: &ID2D1RenderTarget,
        rect: Rect,
        color: Rgb,
        alpha: f32,
        radius: f32,
    ) -> Result<()> {
        let brush = self.text.solid_brush(target, rgb(color, alpha))?;
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: bounds(rect),
                    radiusX: radius,
                    radiusY: radius,
                },
                &brush,
            )
        };
        Ok(())
    }
    pub(crate) fn stroke(
        &self,
        target: &ID2D1RenderTarget,
        rect: Rect,
        color: Rgb,
        width: f32,
        radius: f32,
        alpha: f32,
    ) -> Result<()> {
        let brush = self.text.solid_brush(target, rgb(color, alpha))?;
        unsafe {
            target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: bounds(rect),
                    radiusX: radius,
                    radiusY: radius,
                },
                &brush,
                width,
                None,
            )
        };
        Ok(())
    }
    pub(crate) fn text(
        &self,
        target: &ID2D1RenderTarget,
        rect: Rect,
        text: &str,
        s: Style,
        color: Rgb,
        alpha: f32,
    ) -> Result<()> {
        if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
            return Ok(());
        }
        self.text
            .draw(target, text, bounds(rect), s, rgb(color, alpha))?;
        Ok(())
    }
    // Native adaptation of Lucide pause/play, https://lucide.dev/icons/pause
    // and https://lucide.dev/icons/play. See LICENSE-Lucide bundled with --help.
    fn pause_icon(
        &self,
        target: &ID2D1RenderTarget,
        area: Rect,
        resume: bool,
        pending: bool,
        alpha: f32,
    ) -> Result<()> {
        let x = (area.left + area.right) * 0.5;
        let y = (area.top + area.bottom) * 0.5;
        let p = self.palette;
        if pending {
            self.stroke(
                target,
                r(x - 6., y - 6., 12., 12.),
                p.secondary,
                1.5,
                6.,
                alpha,
            )?;
            self.line(target, [x, y - 4.], [x, y], p.secondary, 1.5, alpha)?;
            return self.line(target, [x, y], [x + 3., y + 2.], p.secondary, 1.5, alpha);
        }
        if resume {
            self.fill(
                target,
                r(x - 13., y - 13., 26., 26.),
                p.chips[0].0,
                alpha,
                13.,
            )?;
            let points = [[x - 4., y - 6.], [x + 6., y], [x - 4., y + 6.]];
            for (i, a) in points.iter().enumerate() {
                self.line(target, *a, points[(i + 1) % 3], p.accent, 2., alpha)?;
                self.fill(target, r(a[0] - 1., a[1] - 1., 2., 2.), p.accent, alpha, 1.)?;
            }
        } else {
            for dx in [-5., 1.5] {
                self.fill(target, r(x + dx, y - 6., 3.5, 12.), p.secondary, alpha, 0.9)?;
            }
        }
        Ok(())
    }

    fn icon(
        &self,
        target: &ID2D1RenderTarget,
        rect: Rect,
        text: &str,
        size: f32,
        color: Rgb,
        alpha: f32,
    ) -> Result<()> {
        let mut s = style(size, false, rect.bottom - rect.top);
        s.face = Face::Icon;
        self.text(target, rect, text, s, color, alpha)
    }
    fn clip<T>(
        &self,
        target: &ID2D1RenderTarget,
        rect: Rect,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        unsafe { target.PushAxisAlignedClip(&bounds(rect), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
        let result = f();
        unsafe { target.PopAxisAlignedClip() };
        result
    }
    fn overlay(
        &self,
        target: &ID2D1RenderTarget,
        rect: Rect,
        radius: f32,
        pressed: bool,
    ) -> Result<()> {
        self.fill(
            target,
            rect,
            if self.palette.dark {
                Rgb(255, 255, 255)
            } else {
                Rgb(0, 0, 0)
            },
            if pressed {
                if self.palette.dark { 0.04 } else { 0.03 }
            } else if self.palette.dark {
                0.06
            } else {
                0.045
            },
            radius,
        )
    }
    fn button(
        &self,
        target: &ID2D1RenderTarget,
        b: &g::ButtonBox,
        accent: bool,
        small: bool,
        o: &RenderOptions<'_>,
    ) -> Result<()> {
        let p = self.palette;
        let alpha = if !b.enabled {
            0.5
        } else if accent && o.hover == Some(&b.target) {
            0.9
        } else {
            1.
        };
        let accent_color = if matches!(&b.target, g::Target::ConfirmDelete(_)) {
            p.bad
        } else {
            p.accent
        };
        self.fill(
            target,
            b.visual,
            if accent { accent_color } else { p.button },
            alpha,
            4.,
        )?;
        if !accent {
            self.stroke(target, b.visual, p.button_border, 1., 4., alpha)?;
        }
        if b.enabled && ((!accent && o.hover == Some(&b.target)) || o.pressed == Some(&b.target)) {
            self.overlay(target, b.visual, 4., o.pressed == Some(&b.target))?;
        }
        let font = if small { 12. } else { 13. };
        let bold = accent && small;
        let width = self.width(&b.label, font as u8, bold)?;
        let glyph = match &b.target {
            g::Target::AddProvider(_) if !small => Some("\u{e710}"),
            _ => None,
        };
        let total_width = width + if glyph.is_some() { 22. } else { 0. };
        let content_x =
            b.visual.left + ((b.visual.right - b.visual.left - total_width) / 2.).max(4.);
        if let Some(glyph) = glyph {
            self.icon(
                target,
                r(
                    content_x,
                    b.visual.top + (b.visual.bottom - b.visual.top - 14.) / 2.,
                    14.,
                    14.,
                ),
                glyph,
                14.,
                if accent { p.on_accent } else { p.text },
                alpha,
            )?;
        }
        let text_x = content_x + if glyph.is_some() { 22. } else { 0. };
        let text_rect = r(
            text_x,
            b.visual.top,
            (width.ceil() + 2.).min((b.visual.right - text_x - 2.).max(0.)),
            b.visual.bottom - b.visual.top,
        );
        self.text(
            target,
            text_rect,
            &b.label,
            style(font, bold, b.visual.bottom - b.visual.top),
            if accent { p.on_accent } else { p.text },
            alpha,
        )
    }
    pub fn tooltip(&self, text: &str, anchor: Rect, scene: Rect) -> Result<Tooltip> {
        let width = (scene.right - scene.left - 16.).clamp(32., 288.);
        let mut s = style(12., false, 16.);
        s.wrap = Wrap::KeepAll;
        let measured = self
            .text
            .measure(text, bounds(r(0., 0., width - 20., 4096.)), s)?;
        let height =
            (measured.required_height + 16.).min((scene.bottom - scene.top - 16.).max(16.));
        let top = if anchor.bottom + 14. + height <= scene.bottom - 8. {
            anchor.bottom + 14.
        } else {
            (anchor.top - 14. - height).max(scene.top + 8.)
        };
        let left = anchor.left.clamp(
            scene.left + 8.,
            (scene.right - 8. - width).max(scene.left + 8.),
        );
        Ok(Tooltip {
            rect: r(left, top, width, height),
            text: text.into(),
        })
    }
    pub fn paint(
        &self,
        target: &ID2D1RenderTarget,
        view: &v2::View,
        scene: &g::Scene,
        o: &RenderOptions<'_>,
    ) -> Result<()> {
        unsafe { target.BeginDraw() };
        let result = self.clip(target, scene.rect, || {
            self.paint_inner(target, view, scene, o)
        });
        let ended = unsafe { target.EndDraw(None, None) };
        result.and(ended)
    }
    fn paint_inner(
        &self,
        target: &ID2D1RenderTarget,
        view: &v2::View,
        scene: &g::Scene,
        o: &RenderOptions<'_>,
    ) -> Result<()> {
        self.fill(target, scene.rect, self.palette.surface, 1., 8.)?;
        self.header(target, view, scene, o)?;
        if !view.empty {
            let chats = scene.conversations.is_some();
            let en = crate::i18n::language() == crate::i18n::UiLanguage::En;
            for (is_chat, label, action) in [
                (
                    false,
                    if en { "Accounts" } else { "계정" },
                    g::Target::Accounts,
                ),
                (
                    true,
                    if en { "Chats" } else { "대화" },
                    g::Target::Conversations,
                ),
            ] {
                let bounds = g::section_bounds(is_chat);
                let left = bounds.left;
                let width = bounds.right - bounds.left;
                let active = chats == is_chat;
                let mut font = style(12., true, 20.);
                font.align = Align::Center;
                if active || o.hover == Some(&action) || o.pressed == Some(&action) {
                    self.fill(
                        target,
                        r(left, 6., width, 30.),
                        self.palette.chips[0].0,
                        1.,
                        6.,
                    )?;
                }
                if active {
                    self.fill(
                        target,
                        r(left + 8., 34., width - 16., 2.),
                        self.palette.accent,
                        1.,
                        1.,
                    )?;
                }
                self.text(
                    target,
                    r(left, 11., width, 22.),
                    label,
                    font,
                    if active {
                        self.palette.accent
                    } else {
                        self.palette.text
                    },
                    1.,
                )?;
            }
        }
        self.clip(target, scene.list, || self.list(target, view, scene, o))?;
        self.footer(target, scene, o)?;
        if let Some(popup) = &scene.popup {
            self.popup(target, view, popup, o)?;
        }
        if let Some(dialog) = &scene.dialog {
            self.dialog(target, view, scene, dialog, o)?;
        }
        if let Some(tip) = o.tooltip {
            self.popup_surface(target, tip.rect, 6.)?;
            self.clip(target, tip.rect, || self.tooltip_text(target, tip))?;
        }
        if let Some(focus) = o.focus
            && let Some(hit) = scene
                .targets
                .iter()
                .rev()
                .find(|h| &h.target == focus && h.enabled)
        {
            let b = hit.rect;
            let outer = r(
                b.left - 3.,
                b.top - 3.,
                b.right - b.left + 6.,
                b.bottom - b.top + 6.,
            );
            self.stroke(target, outer, self.palette.focus_outer, 2., 8., 1.)?;
            self.stroke(
                target,
                r(
                    b.left - 1.,
                    b.top - 1.,
                    b.right - b.left + 2.,
                    b.bottom - b.top + 2.,
                ),
                self.palette.focus_inner,
                1.,
                6.,
                1.,
            )?;
        }
        if o.draw_window_border {
            self.stroke(
                target,
                r(0.5, 0.5, 359., (scene.rect.bottom - 1.).max(0.)),
                self.palette.border,
                1.,
                8.,
                1.,
            )?;
        }
        Ok(())
    }
    fn brand_icon(&self, target: &ID2D1RenderTarget) -> Result<()> {
        use windows::Win32::Graphics::{
            Direct2D::{
                Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT},
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
            },
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        };
        let (mut dpi_x, mut dpi_y) = (96., 96.);
        // SAFETY: both outputs are valid for the duration of the call.
        unsafe { target.GetDpi(&mut dpi_x, &mut dpi_y) };
        let scale = dpi_x / 96.;
        let desired = 20. * scale;
        let size = [16u32, 20, 24, 32, 40]
            .into_iter()
            .min_by_key(|&n| (n as f32 - desired).abs().round() as u32)
            .unwrap_or(20);
        let frame = crate::tray_icon::pixels::frame(size, self.palette.dark)
            .expect("supported header icon size");
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.,
            dpiY: 96.,
        };
        // Snap both edges to whole pixels. Only upscale past the largest frame.
        let side = if desired > 40. {
            desired.round()
        } else {
            size as f32
        };
        let start = |center: f32| (center * scale - side * 0.5).round() / scale;
        let dest = bounds(r(start(25.), start(21.), side / scale, side / scale));
        // SAFETY: frame has size * size pixels, four premultiplied bytes each.
        // The bitmap stays on the creating render target and outlives the draw.
        unsafe {
            let bitmap = target.CreateBitmap(
                D2D_SIZE_U {
                    width: size,
                    height: size,
                },
                Some(frame.as_ptr().cast()),
                size * 4,
                &props,
            )?;
            target.DrawBitmap(
                &bitmap,
                Some(&dest),
                1.,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        Ok(())
    }
    fn header(
        &self,
        target: &ID2D1RenderTarget,
        view: &v2::View,
        scene: &g::Scene,
        o: &RenderOptions<'_>,
    ) -> Result<()> {
        let p = self.palette;
        self.brand_icon(target)?;
        let b = &scene.header.dashboard;
        if o.hover == Some(&b.target) || o.pressed == Some(&b.target) {
            self.fill(target, b.visual, p.chips[0].0, 1., 6.)?;
        }
        let mut link = style(13., true, 20.);
        link.align = Align::Trailing;
        self.text(target, r(230., 11., 92., 20.), &b.label, link, p.accent, 1.)?;
        self.icon(
            target,
            r(329., 14., 14., 14.),
            "\u{e8a7}",
            14.,
            p.accent,
            1.,
        )?;
        self.text(
            target,
            scene.header.title,
            "quota-baton",
            style(17., true, 24.),
            p.text,
            1.,
        )?;
        if let Some(b) = scene.header.banner {
            self.text(
                target,
                b,
                crate::i18n::static_text("코어에 연결할 수 없습니다"),
                style(13., false, 28.),
                p.bad,
                1.,
            )?;
        } else {
            for (summary, rect) in view.summaries.iter().zip(&scene.header.summaries) {
                let y = rect.top + 5.;
                let dot = p.dots[match summary.tone {
                    v2::Tone::Ok => 0,
                    v2::Tone::Warn => 1,
                    v2::Tone::Bad => 2,
                    _ => 3,
                }];
                self.fill(target, r(rect.left, y + 5., 8., 8.), dot, 1., 4.)?;
                let x = rect.left + 14.;
                let name_width = self.width(&summary.provider_label, 13, true)?;
                self.text(
                    target,
                    r(x, y, name_width, 18.),
                    &summary.provider_label,
                    style(13., true, 18.),
                    p.text,
                    1.,
                )?;
                let x = x + name_width + 6.;
                let status = g::summary_status(summary);
                let width = self.width(&status, 12, true)?;
                self.text(
                    target,
                    r(x, y, width, 18.),
                    &status,
                    style(12., true, 18.),
                    p.tone(summary.tone),
                    1.,
                )?;
                if let Some(alert) = g::summary_alert(summary) {
                    self.text(
                        target,
                        r(x + width + 6., y, rect.right - x - width - 6., 18.),
                        &alert,
                        style(12., true, 18.),
                        p.bad,
                        1.,
                    )?;
                }
            }
            if let [first, second] = scene.header.summaries.as_slice()
                && first.top == second.top
            {
                self.fill(
                    target,
                    r(first.right + 7., first.top + 6., 1., 16.),
                    p.border,
                    1.,
                    0.,
                )?;
            }
        }
        for (summary, area) in view
            .summaries
            .iter()
            .filter(|s| !s.flyout_forecast.is_empty())
            .zip(&scene.header.forecasts)
        {
            // 짧은 목표 한 줄은 해당 공급자와 붙여 읽는다. 실제 초기화 시각은 각 막대 옆에 둔다.
            let x = area.right - g::GOAL_TEXT_WIDTH;
            let (cx, cy) = (area.left + 5., area.top + 8.);
            self.stroke(
                target,
                r(cx - 5., cy - 5., 10., 10.),
                p.accent,
                1.25,
                5.,
                1.,
            )?;
            self.line(target, [cx, cy - 3.], [cx, cy], p.accent, 1.25, 1.)?;
            self.line(target, [cx, cy], [cx + 2.5, cy + 1.], p.accent, 1.25, 1.)?;
            self.text(
                target,
                r(area.left + 14., area.top, x - area.left - 14., 16.),
                &summary.provider_label,
                style(12., true, 16.),
                p.accent,
                1.,
            )?;
            let mut s = style(12., false, 16.);
            s.wrap = Wrap::KeepAll;
            self.text(
                target,
                Rect { left: x, ..*area },
                &summary.flyout_forecast,
                s,
                p.text,
                1.,
            )?;
        }
        if let Some(b) = scene.header.note {
            if !scene.core_ok {
                self.text(
                    target,
                    b,
                    o.core_note
                        .unwrap_or(crate::i18n::static_text("코어 상태를 읽지 못했습니다")),
                    style(12., false, 16.),
                    p.secondary,
                    1.,
                )?;
            } else if let Some(warning) = &view.note {
                self.text(target, b, warning, style(12., true, 18.), p.bad, 1.)?;
            } else {
                self.gauge_key(target, scene, view, b)?;
            }
        }
        self.fill(target, scene.header.divider, p.divider, 1., 0.)
    }

    fn goal_symbol(&self, target: &ID2D1RenderTarget, x: f32, y: f32, alpha: f32) -> Result<()> {
        let symbol = g::GoalMarker {
            hit: r(x - 5., y, 10., 6.),
            tooltip: String::new(),
        };
        for (rect, inner) in symbol.bands() {
            let color = if inner {
                crate::v2_colors::GOAL_TICK
            } else {
                crate::v2_colors::PACE_EDGE
            };
            self.fill(target, rect, color, alpha, 0.)?;
        }
        Ok(())
    }

    fn gauge_key(
        &self,
        target: &ID2D1RenderTarget,
        scene: &g::Scene,
        view: &v2::View,
        area: Rect,
    ) -> Result<()> {
        let en = crate::i18n::language() == crate::i18n::UiLanguage::En;
        let p = self.palette;
        let mut regular = false;
        let mut reserve = false;
        for row in view.sections.iter().flat_map(|s| &s.rows) {
            if let Some(usage) = &row.usage {
                regular |= usage
                    .lines
                    .iter()
                    .any(|l| l.window.pace_remaining(row.projected_at).is_some());
                reserve |= usage.lines.iter().any(|l| l.reserve_floor.is_some());
            }
        }
        let mut lines = scene
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .flat_map(|r| &r.usage_lines);
        let credit = lines.clone().any(|line| !line.credit_markers.is_empty());
        let goal = lines.any(|line| line.goal.is_some());
        let mut x = area.left;
        let y = area.top;
        self.fill(target, r(x, y + 7., 14., 4.), p.bars[0], 1., 2.)?;
        x += 19.;
        let left = if en { "Left" } else { "잔여량" };
        self.text(
            target,
            r(x, y, area.right - x, 18.),
            left,
            style(12., false, 18.),
            p.secondary,
            1.,
        )?;
        x += self.width(left, 12, false)?;
        for (show, color, ko, english) in [
            (
                regular,
                Some(crate::v2_colors::PACE_TICK),
                "남은 시간",
                "Time left",
            ),
            (reserve, Some(p.warning), "남겨 둘 양", "Reserve"),
            (
                credit,
                Some(crate::v2_colors::CREDIT_TICK),
                "리셋권",
                "Reset credit",
            ),
            (goal, None, "개인 목표", "My goal"),
        ] {
            if !show {
                continue;
            }
            x += 13.;
            if let Some(color) = color {
                self.fill(
                    target,
                    r(x, y + 4., 4., 10.),
                    crate::v2_colors::PACE_EDGE,
                    1.,
                    0.,
                )?;
                self.fill(target, r(x + 1., y + 5., 2., 8.), color, 1., 0.)?;
                x += 9.;
            } else {
                self.goal_symbol(target, x + 5., y + 6., 1.)?;
                x += 14.;
            }
            let text = if en { english } else { ko };
            self.text(
                target,
                r(x, y, area.right - x, 18.),
                text,
                style(12., false, 18.),
                p.secondary,
                1.,
            )?;
            x += self.width(text, 12, false)?;
        }
        Ok(())
    }
    fn list(
        &self,
        target: &ID2D1RenderTarget,
        view: &v2::View,
        scene: &g::Scene,
        o: &RenderOptions<'_>,
    ) -> Result<()> {
        let p = self.palette;
        let alpha = if scene.core_ok { 1. } else { 0.5 };
        if let Some(feed) = &scene.conversations {
            let top = scene.list.top - scene.offset;
            self.text(
                target,
                r(17., top + 10., 326., 29.),
                &feed.title,
                style(20., true, 28.),
                p.text,
                1.,
            )?;
            let mut note = style(12., false, 16.);
            note.wrap = Wrap::KeepAll;
            self.text(
                target,
                r(17., top + 39., 326., 33.),
                &feed.subtitle,
                note,
                p.secondary,
                1.,
            )?;
            for (index, item) in feed.items.iter().enumerate() {
                let card = g::conversation_rect(scene, index);
                let y = card.top;
                let selected = g::Target::Conversation(item.id.clone());
                if o.hover == Some(&selected) || o.pressed == Some(&selected) {
                    self.overlay(target, card, 6., o.pressed == Some(&selected))?;
                }
                self.text(
                    target,
                    r(18., y + 6., 157., 25.),
                    &item.name,
                    style(17., true, 24.),
                    p.text,
                    1.,
                )?;
                let mut identity = style(12., false, 18.);
                identity.align = Align::Trailing;
                self.text(
                    target,
                    r(175., y + 8., 154., 19.),
                    &item.identity,
                    identity,
                    p.secondary,
                    1.,
                )?;
                self.icon(
                    target,
                    r(333., y + 11., 12., 12.),
                    "\u{e76c}",
                    12.,
                    p.accent,
                    1.,
                )?;
                self.text(
                    target,
                    r(18., y + 32., 324., 22.),
                    &item.status,
                    style(14., true, 21.),
                    if item.waiting { p.warning } else { p.accent },
                    1.,
                )?;
                self.text(
                    target,
                    r(18., y + 55., 324., 19.),
                    &item.reason,
                    style(13., false, 18.),
                    p.secondary,
                    1.,
                )?;
                self.text(
                    target,
                    r(18., y + 78., 324., 21.),
                    &item.action,
                    style(14., true, 20.),
                    p.text,
                    1.,
                )?;
                let mut note = style(13., false, 18.);
                note.wrap = Wrap::KeepAll;
                self.text(
                    target,
                    r(18., y + 100., 324., 37.),
                    &item.note,
                    note,
                    p.secondary,
                    1.,
                )?;
                self.fill(
                    target,
                    r(16., card.bottom - 1., 328., 1.),
                    p.divider,
                    1.,
                    0.,
                )?;
            }
            let y = top + 74. + feed.items.len() as f32 * g::CONVERSATION_HEIGHT;
            self.fill(target, r(0., y, 360., 76.), p.footer, 1., 0.)?;
            if scene.core_ok {
                for (i, s) in view.summaries.iter().take(2).enumerate() {
                    let y = y + 11. + i as f32 * 28.;
                    self.text(
                        target,
                        r(18., y, 75., 20.),
                        &s.provider_label,
                        style(13., true, 19.),
                        p.text,
                        1.,
                    )?;
                    let mut a = style(13., false, 19.);
                    a.align = Align::Trailing;
                    let status = format!("{}  {}", s.verdict.text(), s.detail);
                    self.text(target, r(93., y, 249., 20.), &status, a, p.secondary, 1.)?;
                }
            }
            return Ok(());
        }
        if let Some(empty) = &scene.empty {
            self.text(
                target,
                empty.title,
                crate::i18n::static_text("아직 계정이 없습니다"),
                style(15., true, 20.),
                p.text,
                1.,
            )?;
            let mut s = style(13., false, 20.);
            s.wrap = Wrap::KeepAll;
            self.text(target,empty.body,crate::i18n::static_text("Claude나 Codex 계정을 추가하세요. 한 계정이 한도에 도달하면 다른 계정으로 이어서 처리합니다."),s,p.secondary,1.)?;
            for button in &empty.buttons {
                self.button(target, button, true, false, o)?;
            }
            self.text(
                target,
                r(empty.cli.left, empty.cli.top, 328., 16.),
                crate::i18n::static_text("CPA 계정을 가져오려면 명령줄에서"),
                style(12., false, 16.),
                p.secondary,
                1.,
            )?;
            let mut mono = style(12., false, 16.);
            mono.face = Face::Mono;
            self.text(
                target,
                r(empty.cli.left, empty.cli.top + 16., 328., 16.),
                "quota-baton accounts import cpa",
                mono,
                p.text,
                1.,
            )?;
            return Ok(());
        }
        for section in &scene.sections {
            let model = view
                .sections
                .iter()
                .find(|s| s.provider == section.provider);
            if section.provider != v2::EXCLUDED_GROUP_KEY && section.empty_message.is_none() {
                let band = section.label;
                let (fill, edge) = p.group(&section.provider);
                self.fill(target, band, edge, alpha, 0.)?;
                let inner = Rect {
                    top: band.top + 1.,
                    bottom: band.bottom - 1.,
                    ..band
                };
                self.fill(target, inner, fill, alpha, 0.)?;
                self.text(
                    target,
                    r(16., band.top + 7., 328., 18.),
                    v2::provider_label(&section.provider),
                    style(14., true, 18.),
                    p.text,
                    alpha,
                )?;
                if section.rows.iter().any(|row| !row.usage_lines.is_empty()) {
                    let en = crate::i18n::language() == crate::i18n::UiLanguage::En;
                    let start = section
                        .rows
                        .iter()
                        .flat_map(|row| &row.usage_lines)
                        .find(|line| line.bar.left > line.line.right)
                        .map_or(102., |line| line.bar.left);
                    self.text(
                        target,
                        r(start.min(176.), band.top + 7., 80., 18.),
                        if en { "Remaining" } else { "남은 한도" },
                        style(12., false, 18.),
                        p.secondary,
                        alpha,
                    )?;
                    if section
                        .rows
                        .iter()
                        .any(|row| row.usage_lines.iter().any(|l| l.reset.is_some()))
                    {
                        let mut time = style(12., false, 18.);
                        time.align = Align::Trailing;
                        self.text(
                            target,
                            r(258., band.top + 7., 86., 18.),
                            if en { "Resets" } else { "초기화" },
                            time,
                            p.secondary,
                            alpha,
                        )?;
                    }
                }
            }
            for divider in &section.dividers {
                self.fill(target, *divider, p.divider, alpha, 0.)?;
            }
            for b in section.rows.iter().chain(&section.disabled_rows) {
                if let Some(row) = account(view, &b.id) {
                    self.row(target, row, b, o, alpha)?;
                    if b.disabled_slot || row.paid.is_some() {
                        continue;
                    }
                    let action = match row.raw.user_state.as_str() {
                        "active" => g::Target::Pause(row.raw.id.clone()),
                        "paused" => g::Target::Resume(row.raw.id.clone()),
                        _ => continue,
                    };
                    let pending = scene.core_ok
                        && scene
                            .targets
                            .iter()
                            .any(|t| t.target == action && !t.enabled);
                    let area = g::pause_bounds(b);
                    let resume = matches!(action, g::Target::Resume(_));
                    if o.hover == Some(&action) || o.pressed == Some(&action) {
                        self.overlay(target, area, 6., o.pressed == Some(&action))?;
                    }
                    self.pause_icon(target, area, resume, pending, alpha)?;
                }
            }
            if let Some(b) = section.disclosure {
                let target_ = g::Target::Disclosure(section.provider.clone());
                if o.hover == Some(&target_) || o.pressed == Some(&target_) {
                    self.overlay(target, b, 6., o.pressed == Some(&target_))?;
                }
                let text = model
                    .and_then(|s| s.disclosure.as_deref())
                    .unwrap_or(crate::i18n::static_text("꺼진 계정"));
                let width = self.width(text, 12, false)?;
                self.text(
                    target,
                    r(16., b.top + 8., width, 16.),
                    text,
                    style(12., false, 16.),
                    p.secondary,
                    alpha,
                )?;
                self.icon(
                    target,
                    r(16. + width + 6., b.top + 11., 10., 10.),
                    if section.expanded {
                        "\u{e70d}"
                    } else {
                        "\u{e76c}"
                    },
                    10.,
                    p.secondary,
                    alpha,
                )?;
            }
            if let Some(b) = section.hint {
                self.text(
                    target,
                    b,
                    crate::i18n::static_text("켜면 사용량을 확인한 뒤 바로 이어서 처리합니다."),
                    style(12., false, 16.),
                    p.secondary,
                    alpha,
                )?;
            }
            if let Some(b) = section.empty_message {
                self.text(
                    target,
                    b,
                    model
                        .and_then(|s| s.empty_message.as_deref())
                        .unwrap_or(crate::i18n::static_text("계정이 없습니다")),
                    style(12., false, 16.),
                    p.secondary,
                    alpha,
                )?;
            }
            if let Some(button) = &section.add_button {
                self.button(target, button, false, true, o)?;
            }
        }
        if scene.max_offset > 0. {
            let extent = scene.list.bottom - scene.list.top;
            let height = (extent * extent / scene.content_height.max(extent))
                .max(24.)
                .min(extent);
            let top = scene.list.top + (extent - height) * scene.offset / scene.max_offset;
            self.fill(target, r(354., top, 3., height), p.secondary, 0.45, 1.5)?;
        }
        Ok(())
    }
    /// A small outline key in the plan gap. The text label remains visible
    /// independently of the mark and works with or without the icon fonts.
    fn paid_key_mark(&self, target: &ID2D1RenderTarget, area: Rect, alpha: f32) -> Result<()> {
        let (x, y) = (area.left, area.top);
        let ink = self.palette.secondary;
        self.stroke(target, r(x + 1., y + 1., 6., 6.), ink, 1.4, 3., alpha)?;
        for (from, to) in [
            ([6., 6.], [12.5, 12.5]),
            ([9., 9.], [11., 7.]),
            ([12., 12.], [13.5, 10.5]),
        ] {
            self.line(
                target,
                [x + from[0], y + from[1]],
                [x + to[0], y + to[1]],
                ink,
                1.5,
                alpha,
            )?;
        }
        Ok(())
    }

    fn paid_usage(
        &self,
        target: &ID2D1RenderTarget,
        paid: &v2::PaidRow,
        b: &g::RowBox,
        alpha: f32,
    ) -> Result<()> {
        let p = self.palette;
        let Some(mut line) = b.usage else {
            return Ok(());
        };
        if let Some(fraction) = paid.remaining_fraction.filter(|value| value.is_finite()) {
            // Explicitly name the remaining quantity: the dollar pair to its
            // left expresses spending, in the opposite direction to the bar.
            let left = paid_remaining(fraction);
            let width = self.width(&left, 12, false)?.ceil();
            if width + 8. + self.width(&paid.detail, 12, true)? <= line.right - line.left {
                let mut s = style(12., false, 16.);
                s.align = Align::Trailing;
                self.text(
                    target,
                    r(line.right - width, line.top, width, 16.),
                    &left,
                    s,
                    p.secondary,
                    alpha,
                )?;
                line.right -= width + 8.;
            }
        }
        self.text(
            target,
            line,
            &paid.detail,
            style(12., true, 16.),
            p.text,
            alpha,
        )?;
        if let Some(track) = b.bar {
            self.fill(target, track, p.track, alpha, 2.)?;
            if let Some(fill) = b.bar_fill {
                let ink = if !paid.enabled {
                    p.bars[3]
                } else if paid.remaining_fraction.is_some_and(|left| left <= 0.1) {
                    p.bars[2]
                } else {
                    p.bars[1]
                };
                self.fill(target, fill, ink, alpha, 2.)?;
            }
        }
        Ok(())
    }

    fn row(
        &self,
        target: &ID2D1RenderTarget,
        row: &v2::AccountRow,
        b: &g::RowBox,
        o: &RenderOptions<'_>,
        alpha: f32,
    ) -> Result<()> {
        let p = self.palette;
        let row_target = g::Target::Row(row.raw.id.clone());
        if o.hover == Some(&row_target) || o.pressed == Some(&row_target) {
            self.overlay(target, b.hover, 6., o.pressed == Some(&row_target))?;
        }
        let disabled = b.disabled_slot && row.raw.user_state == "disabled";
        self.text(
            target,
            b.name,
            &row.name,
            if b.compact_reason.is_some() {
                style(13., false, 18.)
            } else {
                style(15., !disabled, 20.)
            },
            if disabled { p.secondary } else { p.text },
            alpha,
        )?;
        if let (Some(plan), Some(rect)) = (&row.plan, b.plan) {
            self.text(
                target,
                rect,
                plan,
                style(12., false, 16.),
                p.secondary,
                alpha,
            )?;
        }
        if let Some(key) = b.paid_key {
            self.paid_key_mark(target, key, alpha)?;
        }
        if let Some(reason) = &b.compact_reason {
            self.text(
                target,
                reason.rect,
                &reason.text,
                style(12., false, 16.),
                if o.errors.contains(&row.raw.id) {
                    p.bad
                } else {
                    p.secondary
                },
                alpha,
            )?;
            return self.icon(target, b.more, "\u{e712}", 16., p.secondary, alpha);
        }
        if let (Some(note), Some(rect)) = (&row.outside_note, b.outside_note) {
            let mut s = style(12., false, 16.);
            s.wrap = Wrap::KeepAll;
            self.text(target, rect, note, s, p.secondary, alpha)?;
        }
        for (line, rect) in g::row_notes(row).zip(&b.subscription) {
            let mut s = style(12., false, 16.);
            s.wrap = Wrap::KeepAll;
            self.text(target, *rect, line, s, p.secondary, alpha)?;
        }
        if let (Some(chip), Some(rect)) = (&row.chip, b.chip) {
            let (bg, fg) = p.chip(chip.tone);
            self.fill(target, rect, bg, alpha, 5.)?;
            self.text(
                target,
                r(rect.left + 8., rect.top, rect.right - rect.left - 16., 20.),
                &chip.text,
                style(12., true, 20.),
                fg,
                alpha,
            )?;
        }
        self.icon(target, b.more, "\u{e712}", 16., p.secondary, alpha)?;
        if let Some(paid) = &row.paid {
            return self.paid_usage(target, paid, b, alpha);
        }
        if let (Some(usage), Some(rect)) = (&row.usage, b.usage) {
            if usage.lines.is_empty() {
                self.text(
                    target,
                    rect,
                    crate::i18n::static_text("사용량 확인 전"),
                    style(12., false, 16.),
                    p.secondary,
                    alpha,
                )?;
            } else {
                let mut label_width: f32 = 0.;
                for line in &usage.lines {
                    label_width = label_width.max(self.width(&line.window.label, 12, false)?);
                }
                for (line, boxes) in usage.lines.iter().zip(&b.usage_lines) {
                    let rest = g::remaining_text(&line.window);
                    let rest_width = self.width(&rest, 12, true)?;
                    let label_width = label_width
                        .min((boxes.line.right - boxes.line.left - rest_width - 4.).max(0.));
                    self.text(
                        target,
                        r(boxes.line.left, boxes.line.top, label_width, 16.),
                        &line.window.label,
                        style(12., false, 16.),
                        p.secondary,
                        alpha,
                    )?;
                    let mut number = style(12., true, 16.);
                    if boxes.bar.left > boxes.line.right {
                        number.align = Align::Trailing;
                    }
                    self.text(
                        target,
                        r(
                            boxes.line.left + label_width + 4.,
                            boxes.line.top,
                            (boxes.line.right - boxes.line.left - label_width - 4.).max(0.),
                            16.,
                        ),
                        &rest,
                        number,
                        p.text,
                        alpha,
                    )?;
                    if let Some(reset) = g::reset_time(row, &line.window)
                        && let Some(reset_rect) = boxes.reset
                    {
                        let mut s = style(12., false, 16.);
                        s.align = Align::Trailing;
                        self.text(target, reset_rect, &reset, s, p.secondary, alpha)?;
                    }
                    self.fill(target, boxes.bar, p.track, alpha, 2.)?;
                    if line.bar_tone == v2::BarTone::Limit {
                        let mut x = boxes.bar.left;
                        while x < boxes.bar.right {
                            self.fill(
                                target,
                                Rect {
                                    left: x,
                                    right: (x + 4.).min(boxes.bar.right),
                                    ..boxes.bar
                                },
                                p.chip(v2::Tone::Limit).0,
                                alpha,
                                0.,
                            )?;
                            x += 7.;
                        }
                    }
                    if let Some(fill) = boxes.fill {
                        let color = match line.bar_tone {
                            v2::BarTone::Ok => p.bars[0],
                            v2::BarTone::Low => p.bars[1],
                            v2::BarTone::Critical => p.bars[2],
                            v2::BarTone::Paused => p.bars[3],
                            v2::BarTone::Limit => p.chip(v2::Tone::Limit).0,
                        };
                        self.fill(target, fill, color, alpha, 2.)?;
                    }
                    if let Some(floor) = line.reserve_floor {
                        // D41: the reserve floor, in remaining percent. Same
                        // outlined tick as the pace marker so it shows on the
                        // track and on every fill, but amber (warn text), not
                        // white. The pace marker is drawn after it and stays on
                        // top where the two meet.
                        let (edge, tick) = g::pace_marker(boxes.bar, f32::from(floor) / 100.);
                        self.fill(target, edge, crate::v2_colors::PACE_EDGE, alpha, 0.)?;
                        self.fill(target, tick, p.warning, alpha, 0.)?;
                    }
                    if let Some(fraction) = line.window.pace_remaining(o.now.into()) {
                        let (edge, tick) = g::pace_marker(boxes.bar, fraction);
                        self.fill(target, edge, crate::v2_colors::PACE_EDGE, alpha, 0.)?;
                        self.fill(target, tick, crate::v2_colors::PACE_TICK, alpha, 0.)?;
                    }
                    for marker in &boxes.credit_markers {
                        self.fill(target, marker.edge, crate::v2_colors::PACE_EDGE, alpha, 0.)?;
                        self.fill(
                            target,
                            marker.tick,
                            crate::v2_colors::CREDIT_TICK,
                            alpha,
                            0.,
                        )?;
                    }
                    if let Some(goal) = &boxes.goal {
                        for (rect, inner) in goal.bands() {
                            let color = if inner {
                                crate::v2_colors::GOAL_TICK
                            } else {
                                crate::v2_colors::PACE_EDGE
                            };
                            self.fill(target, rect, color, alpha, 0.)?;
                        }
                    }
                }
            }
        }
        if let (Some(line), Some(area)) = (g::visible_forecast(row), b.forecast) {
            let mut s = style(12., row.forecast_warning, 16.);
            s.wrap = Wrap::KeepAll;
            self.text(
                target,
                area,
                line,
                s,
                if row.forecast_warning {
                    p.warning
                } else {
                    p.secondary
                },
                alpha,
            )?;
        }
        if let (Some(credits), Some(rect)) = (&row.credits, b.credits) {
            self.text(
                target,
                rect,
                &credits.text,
                style(12., false, 16.),
                p.tone(credits.tone),
                alpha,
            )?;
        }
        if let (Some(text), Some(area)) = (g::visible_inventory(row), b.reset_credits) {
            let mut s = style(12., false, 16.);
            s.wrap = Wrap::KeepAll;
            self.text(target, area, text, s, p.secondary, alpha)?;
        }
        if let (Some(reason), Some(rect)) = (&row.reason, b.reason) {
            self.text(
                target,
                rect,
                reason,
                style(12., false, 16.),
                if o.errors.contains(&row.raw.id) {
                    p.bad
                } else {
                    p.secondary
                },
                alpha,
            )?;
        }
        if let Some(button) = &b.reset_credit_action {
            self.button(target, button, false, true, o)?;
        }
        if let Some(button) = &b.button {
            let accent = row.action.as_ref().is_some_and(|a| a.accent);
            self.button(target, button, accent, true, o)?;
        }
        Ok(())
    }
    fn footer(
        &self,
        target: &ID2D1RenderTarget,
        scene: &g::Scene,
        o: &RenderOptions<'_>,
    ) -> Result<()> {
        let p = self.palette;
        self.fill(target, scene.footer.rect, p.footer, 1., 0.)?;
        self.fill(
            target,
            r(0., scene.footer.rect.top, 360., 1.),
            p.divider,
            1.,
            0.,
        )?;
        for b in &scene.footer.buttons {
            let opened = match &b.target {
                g::Target::Footer(g::FooterAction::Settings) => scene
                    .popup
                    .as_ref()
                    .is_some_and(|x| x.rect.right - x.rect.left == 240.),
                g::Target::Footer(g::FooterAction::Quit) => scene
                    .popup
                    .as_ref()
                    .is_some_and(|x| x.rect.right - x.rect.left == 300.),
                _ => false,
            };
            if opened || o.hover == Some(&b.target) || o.pressed == Some(&b.target) {
                self.overlay(target, b.visual, 4., o.pressed == Some(&b.target))?;
            }
            let glyph = match b.target {
                g::Target::Footer(g::FooterAction::Add) => "\u{e710}",
                g::Target::Footer(g::FooterAction::Settings) => "\u{e713}",
                _ => "\u{e7e8}",
            };
            let alpha = if b.enabled { 1. } else { 0.5 };
            self.icon(
                target,
                r(b.visual.left + 8., b.visual.top + 9., 14., 14.),
                glyph,
                14.,
                p.text,
                alpha,
            )?;
            self.text(
                target,
                r(
                    b.visual.left + 28.,
                    b.visual.top + 7.,
                    b.visual.right - b.visual.left - 36.,
                    18.,
                ),
                &b.label,
                style(13., false, 18.),
                p.text,
                alpha,
            )?;
        }
        if let Some(text) = o.last_success.and_then(|at| v2::stale_notice(at, o.now)) {
            let mut s = style(12., false, 16.);
            s.align = Align::Trailing;
            self.text(target, scene.footer.stale_space, &text, s, p.secondary, 1.)?;
        }
        Ok(())
    }
    fn popup_surface(&self, target: &ID2D1RenderTarget, rect: Rect, radius: f32) -> Result<()> {
        let opacity = if self.palette.dark { 0.055 } else { 0.022 };
        for spread in (1..=6).rev() {
            let s = spread as f32;
            self.fill(
                target,
                r(
                    rect.left - s,
                    rect.top + 4. - s,
                    rect.right - rect.left + 2. * s,
                    rect.bottom - rect.top + 2. * s,
                ),
                Rgb(0, 0, 0),
                opacity,
                radius + s,
            )?;
        }
        self.fill(target, rect, self.palette.popup, 1., radius)?;
        self.stroke(target, rect, self.palette.popup_border, 1., radius, 1.)
    }
    fn popup(
        &self,
        target: &ID2D1RenderTarget,
        view: &v2::View,
        popup: &g::PopupBox,
        o: &RenderOptions<'_>,
    ) -> Result<()> {
        let p = self.palette;
        self.popup_surface(target, popup.rect, 8.)?;
        let row = popup.items.iter().find_map(|item| {
            let g::Target::Menu { id: Some(id), .. } = &item.target else {
                return None;
            };
            account(view, id)
        });
        self.clip(target, popup.clip, || {
            for line in &popup.info {
                if let Some(row) = row {
                    if let Some(index) = row
                        .menu
                        .window_lines
                        .iter()
                        .position(|text| text == &line.text)
                        && let Some(window) = row
                            .windows
                            .iter()
                            .filter(|w| w.account_scoped || w.remaining.is_some())
                            .nth(index)
                    {
                        let value = window.remaining.map_or_else(
                            || crate::i18n::static_text("사용량 확인 전").into(),
                            |n| {
                                crate::i18n::format("{0}% 남음", &[v2::remaining_number(window, n)])
                            },
                        );
                        let rest = window
                            .reset_text
                            .as_deref()
                            .map_or(String::new(), |s| format!(" · {s}"))
                            + if window.model_limited {
                                crate::i18n::static_text(" · 사용 제한")
                            } else {
                                ""
                            };
                        self.value_line(
                            target,
                            line.rect,
                            &window.label,
                            &value,
                            &rest,
                            window.remaining.is_some(),
                        )?;
                        continue;
                    }
                    if row.menu.credits_line.as_ref() == Some(&line.text) {
                        self.value_line(
                            target,
                            line.rect,
                            crate::i18n::static_text("크레딧"),
                            line.text
                                .strip_prefix(crate::i18n::static_text("크레딧 "))
                                .unwrap_or(crate::i18n::static_text("확인 전")),
                            "",
                            true,
                        )?;
                        continue;
                    }
                }
                self.text(
                    target,
                    line.rect,
                    &line.text,
                    style(
                        if line.emphasized { 13. } else { 12. },
                        line.emphasized,
                        if line.emphasized { 18. } else { 16. },
                    ),
                    if line.emphasized {
                        p.text
                    } else if row
                        .is_some_and(|r| r.menu.refresh_warning.as_ref() == Some(&line.text))
                    {
                        p.bad
                    } else {
                        p.secondary
                    },
                    1.,
                )?;
            }
            for separator in &popup.separators {
                self.fill(target, *separator, p.popup_border, 1., 0.)?;
            }
            for item in &popup.items {
                if item.enabled
                    && (o.hover == Some(&item.target)
                        || o.focus == Some(&item.target)
                        || o.pressed == Some(&item.target))
                {
                    self.overlay(target, item.rect, 4., o.pressed == Some(&item.target))?;
                }
                let alpha = if item.enabled { 1. } else { 0.5 };
                if let Some(lead) = item.lead {
                    if let Some(checked) = item.checked {
                        let box_ = r(lead.left, lead.top, 16., 16.);
                        if checked {
                            self.fill(target, box_, p.accent, alpha, 3.)?;
                            self.icon(target, lead, "\u{e73e}", 12., p.on_accent, alpha)?;
                        } else {
                            self.stroke(target, box_, p.check_border, 1., 3., alpha)?;
                        }
                    } else if let g::Target::Menu { action, .. } = &item.target {
                        self.icon(target, lead, menu_glyph(action), 16., p.secondary, alpha)?;
                    }
                }
                self.text(
                    target,
                    item.label,
                    &item.text,
                    style(13., false, 18.),
                    p.text,
                    alpha,
                )?;
                if let (Some(detail), Some(rect)) = (&item.detail, item.subtitle) {
                    let mut s = style(12., false, 16.);
                    s.wrap = Wrap::KeepAll;
                    let wrapped;
                    let detail = if matches!(item.target, g::Target::SelectResetCredit { .. }) {
                        wrapped = self.wrap_tokens(detail, 12, false)?;
                        &wrapped
                    } else {
                        detail
                    };
                    self.text(target, rect, detail, s, p.secondary, alpha)?;
                }
            }
            Ok(())
        })
    }
    fn value_line(
        &self,
        target: &ID2D1RenderTarget,
        rect: Rect,
        label: &str,
        value: &str,
        rest: &str,
        bold: bool,
    ) -> Result<()> {
        let p = self.palette;
        self.text(
            target,
            r(rect.left, rect.top, 44., 16.),
            label,
            style(12., false, 16.),
            p.secondary,
            1.,
        )?;
        let width = self
            .width(value, 12, bold)?
            .min((rect.right - rect.left - 44.).max(0.));
        self.text(
            target,
            r(rect.left + 44., rect.top, width, 16.),
            value,
            style(12., bold, 16.),
            if bold { p.text } else { p.secondary },
            1.,
        )?;
        self.text(
            target,
            r(
                rect.left + 44. + width,
                rect.top,
                (rect.right - rect.left - 44. - width).max(0.),
                16.,
            ),
            rest,
            style(12., false, 16.),
            p.secondary,
            1.,
        )
    }
    fn tooltip_text(&self, target: &ID2D1RenderTarget, tip: &Tooltip) -> Result<()> {
        let mut y = tip.rect.top + 8.;
        let mut s = style(12., false, 16.);
        s.wrap = Wrap::KeepAll;
        for paragraph in tip.text.split('\n') {
            let remaining = tip.rect.bottom - 8. - y;
            if remaining < 16. {
                break;
            }
            let mut layout = self.text.layout(
                paragraph,
                bounds(r(
                    tip.rect.left + 10.,
                    y,
                    tip.rect.right - tip.rect.left - 20.,
                    remaining,
                )),
                s,
            )?;
            let mut emphasis = Vec::new();
            if let Some((label, _)) = paragraph.split_once(crate::i18n::static_text(" 사용량:"))
            {
                emphasis.push(crate::i18n::format("{0} 사용량", &[label.to_string()]));
            }
            for (end, _) in paragraph.match_indices(crate::i18n::static_text("% 남음")) {
                let start = paragraph[..end]
                    .char_indices()
                    .rev()
                    .find(|(_, c)| c.is_whitespace())
                    .map_or(0, |(i, c)| i + c.len_utf8());
                emphasis.push(
                    paragraph[start..end + crate::i18n::static_text("% 남음").len()].to_owned(),
                );
            }
            if let Some(amount) = paragraph
                .strip_prefix(crate::i18n::static_text("크레딧 잔액 "))
                .and_then(|s| s.split_whitespace().next())
            {
                emphasis.push(amount.into());
            }
            let refs = emphasis.iter().map(String::as_str).collect::<Vec<_>>();
            layout.emphasize(&refs)?;
            layout.draw(
                target,
                rgb(
                    if paragraph.ends_with(crate::i18n::static_text("에 초기화됩니다."))
                        || paragraph.starts_with(crate::i18n::static_text("막대는 "))
                    {
                        self.palette.secondary
                    } else {
                        self.palette.text
                    },
                    1.,
                ),
            )?;
            y += layout.metrics.required_height;
        }
        Ok(())
    }
    fn dialog(
        &self,
        target: &ID2D1RenderTarget,
        view: &v2::View,
        _scene: &g::Scene,
        d: &g::DialogBox,
        o: &RenderOptions<'_>,
    ) -> Result<()> {
        let p = self.palette;
        self.fill(
            target,
            d.scrim,
            Rgb(0, 0, 0),
            if p.dark { 0.35 } else { 0.2 },
            0.,
        )?;
        self.popup_surface(target, d.card, 8.)?;
        let credit_id = d.buttons.iter().find_map(|b| {
            if let g::Target::ConfirmCredits(id) = &b.target {
                Some(id.as_str())
            } else {
                None
            }
        });
        let delete_id = d.buttons.iter().find_map(|b| {
            if let g::Target::ConfirmDelete(id) = &b.target {
                Some(id.as_str())
            } else {
                None
            }
        });
        let credit = credit_id
            .and_then(|id| account(view, id))
            .and_then(|row| row.menu.credits_enable_confirmation.as_ref());
        let title = if let Some(title) = &d.title_text {
            title.as_str()
        } else if d.reset_title {
            crate::i18n::static_text(
                if d.buttons
                    .iter()
                    .any(|b| matches!(b.target, g::Target::ConfirmResetCredit(_)))
                {
                    "리셋권 상세 정보"
                } else {
                    "리셋권"
                },
            )
        } else if d.takeover_body.is_some() {
            if d.buttons[0].target == g::Target::TakeoverCommit {
                crate::i18n::static_text("가져오기 확인")
            } else {
                crate::i18n::static_text("다른 앱에서 계정 가져오기")
            }
        } else {
            credit.map_or(crate::i18n::static_text("계정 삭제"), |c| c.title)
        };
        self.text(target, d.title, title, style(14., true, 20.), p.text, 1.)?;
        self.clip(target, d.body, || {
            if let Some(body) = &d.takeover_body {
                let mut s = style(13., false, 20.);
                s.wrap = Wrap::KeepAll;
                self.text(
                    target,
                    r(
                        d.body.left,
                        d.body.top - d.body_offset,
                        d.body.right - d.body.left,
                        d.body_height.max(20.),
                    ),
                    &self.takeover_wrap(body)?,
                    s,
                    p.text,
                    1.,
                )?;
            } else if let Some(credit) = credit {
                let mut s = style(13., false, 20.);
                s.wrap = Wrap::KeepAll;
                self.text(target, d.body, &credit.body, s, p.text, 1.)?;
            } else if let Some(row) = delete_id.and_then(|id| account(view, id)) {
                self.text(
                    target,
                    r(d.body.left, d.body.top, d.body.right - d.body.left, 20.),
                    row.raw.email.as_deref().unwrap_or(&row.name),
                    style(13., true, 20.),
                    p.text,
                    1.,
                )?;
                self.text(
                    target,
                    r(
                        d.body.left,
                        d.body.top + 20.,
                        d.body.right - d.body.left,
                        20.,
                    ),
                    crate::i18n::static_text("계정을 quota-baton에서 삭제할까요?"),
                    style(13., false, 20.),
                    p.text,
                    1.,
                )?;
                self.text(
                    target,
                    r(
                        d.body.left,
                        d.body.top + 44.,
                        d.body.right - d.body.left,
                        16.,
                    ),
                    crate::i18n::static_text("제공자 쪽 로그인은 취소되지 않습니다."),
                    style(12., false, 16.),
                    p.secondary,
                    1.,
                )?;
            }
            Ok(())
        })?;
        self.fill(target, d.button_bar, p.footer, 1., 0.)?;
        self.fill(target, d.divider, p.divider, 1., 0.)?;
        for b in &d.buttons {
            self.button(
                target,
                b,
                !matches!(b.target, g::Target::CancelDialog),
                false,
                o,
            )?;
        }
        Ok(())
    }
}

fn paid_remaining(fraction: f64) -> String {
    let percentage = fraction.clamp(0., 1.) * 100.;
    let amount = if percentage > 0. && percentage < 0.1 {
        "<0.1".into()
    } else if percentage > 99.9 && percentage < 100. {
        ">99.9".into()
    } else {
        format!("{percentage:.1}").trim_end_matches(".0").to_owned()
    };
    crate::i18n::format("{0}% 남음", &[amount])
}

fn menu_glyph(action: &g::MenuAction) -> &'static str {
    match action {
        g::MenuAction::RefreshResetCredits | g::MenuAction::UseResetCredit => "\u{e72c}",
        g::MenuAction::RefreshUsage => "\u{e72c}",
        g::MenuAction::Relogin => "\u{e8d7}",
        g::MenuAction::RefreshToken => "\u{e895}",
        g::MenuAction::Pause => "\u{e769}",
        g::MenuAction::Resume => "\u{e768}",
        g::MenuAction::Disable | g::MenuAction::PaidDisable => "\u{e7e8}",
        g::MenuAction::Enable => "\u{e8fb}",
        g::MenuAction::Delete => "\u{e74d}",
        g::MenuAction::OpenAccount | g::MenuAction::PaidSettings => "\u{e713}",
        g::MenuAction::AddClaude | g::MenuAction::AddCodex | g::MenuAction::AddPaid => "\u{e710}",
        _ => "",
    }
}

#[cfg(test)]
mod r6_render_tests {
    use super::*;

    #[test]
    fn daily_remaining_label_never_rounds_a_partial_budget_to_empty_or_full() {
        use crate::i18n::{UiLanguage, with_language};
        with_language(UiLanguage::Ko, || {
            assert_eq!(paid_remaining(0.), "0% 남음");
            assert_eq!(paid_remaining(0.997), "99.7% 남음");
            assert_eq!(paid_remaining(1.), "100% 남음");
        });
        with_language(UiLanguage::En, || {
            assert_eq!(paid_remaining(0.0001), "<0.1% remaining");
            assert_eq!(paid_remaining(0.9999), ">99.9% remaining");
        });
    }

    #[test]
    fn r6_long_paths_measure_the_same_full_body_that_scrolls() -> Result<()> {
        let renderer = Renderer::new(false)?;
        let view = v2::project("{\"accounts\":[]}", std::time::SystemTime::UNIX_EPOCH).unwrap();
        for path in [
            format!("C:/{}", "long-directory/".repeat(50)),
            format!("C:/{}", "긴한글폴더/".repeat(50)),
        ] {
            let body = format!(
                "원본 경로: {path}\n마지막 갱신: 알 수 없음\n원래 앱 실행 중: 감지되지 않음"
            );
            let wrapped = renderer.takeover_wrap(&body)?;
            // Presentation line breaks must preserve every path character.
            assert_eq!(wrapped.replace('\n', ""), body.replace('\n', ""));
            let mut s = style(13., false, 20.);
            s.wrap = Wrap::KeepAll;
            let measured = renderer
                .text
                .layout(&wrapped, bounds(r(0., 0., 288., 65536.)), s)?;
            assert!(!measured.metrics.trimmed);
            assert!(measured.metrics.total_lines > 10);
            let mut p = g::Presentation {
                overlay: g::Overlay::TakeoverCard {
                    body,
                    confirming: true,
                    ready: true,
                    replace: false,
                },
                popup_offset: 100_000.,
                ..Default::default()
            };
            renderer.measure(&view, &mut p)?;
            assert_eq!(p.credits_body_lines, measured.metrics.total_lines);
            for cap in [240., 480., 800.] {
                let scene = g::Scene::build(&view, p.clone(), cap);
                let dialog = scene.dialog.unwrap();
                assert_eq!(dialog.body_height, measured.metrics.required_height);
                assert!((dialog.body_offset + g::h(dialog.body) - dialog.body_height).abs() < 0.1);
                assert!(
                    dialog
                        .buttons
                        .iter()
                        .all(|b| b.hit.bottom <= dialog.card.bottom)
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod n10_outside_note_render_tests {
    use super::*;
    use windows::Win32::{
        Graphics::{
            Direct2D::{
                Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT},
                D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
                D2D1CreateFactory, ID2D1Factory,
            },
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Imaging::{
                CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
                WICBitmapCacheOnLoad,
            },
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    /// Two accounts with one label differ only by the ID in front of it, so no
    /// chip or folded reason may cut that ID, in either language.
    #[test]
    fn long_chips_keep_same_label_accounts_apart() -> Result<()> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        }
        let _apartment = Apartment;
        let renderer = Renderer::new(false)?;
        let cooling = |scope: &str, reason: &str| serde_json::json!({"kind":"cooling","scope":scope,"reason":reason});
        let ready = serde_json::json!({"kind":"ready"});
        let relogin = serde_json::json!({"kind":"needs_relogin"});
        let cases = [
            ("free plan", "active", ready.clone(), false),
            ("reserve", "active", ready.clone(), true),
            ("in use", "active", ready.clone(), false),
            ("drain", "active", ready.clone(), false),
            ("drain reserve", "active", ready.clone(), true),
            (
                "account limit",
                "active",
                cooling("account", "quota"),
                false,
            ),
            (
                "model limit",
                "active",
                cooling("model:claude-opus-5-6", "quota"),
                true,
            ),
            ("auth", "active", cooling("account", "auth"), false),
            ("link", "active", cooling("account", "link_stale"), false),
            ("payment", "active", cooling("account", "payment"), false),
            (
                "permission",
                "active",
                cooling("account", "permission"),
                false,
            ),
            ("store", "active", cooling("account", "store_error"), false),
            ("relogin", "active", relogin.clone(), false),
            ("paused", "paused", ready.clone(), false),
            ("paused relogin", "paused", relogin.clone(), false),
            ("off relogin", "disabled", relogin, false),
        ];
        let mut cut = vec![];
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || -> Result<()> {
                for (case, user_state, health, blocked) in &cases {
                    let accounts: Vec<_> = ["cl-8a652c", "cl-8d41f3"]
                        .iter()
                        .map(|id| {
                            serde_json::json!({
                                "id":id, "provider":"claude", "label":"Research", "plan":if *case == "free plan" { "free" } else { "max_20x" },
                                "user_state":user_state, "health":health, "active_sessions":1,
                                "drain":case.starts_with("drain"),
                                "source":{"kind":"oauth"}, "reserve_5h":45, "reserve_blocked":blocked
                            })
                        })
                        .collect();
                    let wire = serde_json::json!({"accounts":accounts});
                    let view = v2::project(&wire.to_string(), SystemTime::UNIX_EPOCH).unwrap();
                    let mut p = g::Presentation::default();
                    p.expanded.insert("claude".into(), true);
                    p.expanded.insert(v2::EXCLUDED_GROUP_KEY.into(), true);
                    renderer.measure(&view, &mut p)?;
                    let scene = g::Scene::build(&view, p, 1200.);
                    let boxes = scene.row("cl-8a652c").expect(case);
                    let row = view
                        .sections
                        .iter()
                        .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
                        .find(|r| r.raw.id == "cl-8a652c")
                        .expect(case);
                    let (size, bold) = if row.excluded_reason.is_some() {
                        (13, false)
                    } else {
                        (15, true)
                    };
                    let full = renderer.width(&row.name, size, bold)?;
                    let id = renderer.width("cl-8a652c · R…", size, bold)?;
                    let width = boxes.name.right - boxes.name.left;
                    println!(
                        "{language:?} {case}: {:?} name {width:.0}/{full:.0} (id {id:.0}) plan {}",
                        row.chip.as_ref().map(|c| c.text.as_str()),
                        boxes.plan.is_some()
                    );
                    assert!(row.name.starts_with("cl-8a652c"), "{case}: {}", row.name);
                    if case.starts_with("drain") {
                        let chip = boxes.chip.expect(case);
                        assert!(boxes.name.right < chip.left && chip.right <= 280.);
                        assert_eq!(boxes.subscription.len(), g::row_notes(row).count());
                        assert_eq!(row.intake_note.is_some(), *case == "drain reserve");
                    }
                    if width < id {
                        cut.push(format!("{language:?} {case}: {width} of {full}"));
                    }
                    if matches!(*case, "reserve" | "in use") {
                        assert!(width >= full - 2., "{case}: full name must fit");
                    }
                }
                Ok(())
            })?;
        }
        assert!(cut.is_empty(), "names cut into the ID: {cut:#?}");
        Ok(())
    }

    #[test]
    fn n10_outside_note_paints_ko_en_without_consuming_identity_or_controls() -> Result<()> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        }
        let _apartment = Apartment;
        let renderer = Renderer::new(false)?;
        let wic: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || -> Result<()> {
                for (user_state, health) in [
                    ("active", serde_json::json!({"kind":"ready"})),
                    (
                        "active",
                        serde_json::json!({"kind":"cooling", "scope":"account", "reason":"link_stale"}),
                    ),
                    ("disabled", serde_json::json!({"kind":"ready"})),
                ] {
                    let wire = serde_json::json!({"accounts":[{
                        "id":"synthetic-note", "provider":"codex", "label":"Synthetic very long account identity to exercise ellipsis",
                        "plan":"plus", "user_state":user_state, "health":health,
                        "source":{"kind":"cpa","mode":"adopted"}, "outside_used":true,
                        "allow_credits":true, "credits_in_use":true
                    }]});
                    let view = v2::project(&wire.to_string(), SystemTime::UNIX_EPOCH).unwrap();
                    let row = view
                        .sections
                        .iter()
                        .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
                        .next()
                        .unwrap();
                    let mut presentation = g::Presentation::default();
                    presentation.expanded.insert("codex".into(), true);
                    presentation
                        .expanded
                        .insert(v2::EXCLUDED_GROUP_KEY.into(), true);
                    renderer.measure(&view, &mut presentation)?;
                    let scene = g::Scene::build(&view, presentation.clone(), 800.);
                    let boxes = scene
                        .sections
                        .iter()
                        .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
                        .next()
                        .unwrap();
                    assert_eq!(g::WIDTH, 360.);
                    assert!(
                        boxes.name.right > boxes.name.left,
                        "name must remain visible with all applicable controls"
                    );
                    assert!(boxes.more.left >= boxes.name.right);
                    if let Some(chip) = boxes.chip {
                        assert!(boxes.plan.unwrap_or(boxes.name).right <= chip.left);
                    }
                    assert!(row.raw.outside_used);
                    assert_eq!(row.raw.credits_in_use, Some(true));
                    assert!(row.raw.allow_credits);
                    assert!(
                        matches!(&row.raw.source, v2::Source::Object(source) if source.kind == "cpa" && source.mode.as_deref() == Some("adopted"))
                    );
                    if user_state == "disabled" {
                        assert!(row.excluded_reason.is_some());
                        assert!(row.action.is_none(), "off accounts keep only menu actions");
                        presentation.overlay = g::Overlay::RowMenu(row.raw.id.clone());
                        let menu_scene = g::Scene::build(&view, presentation.clone(), 800.);
                        assert!(menu_scene.popup.as_ref().unwrap().items.iter().any(|item| {
                            item.enabled
                                && matches!(&item.target,
                                g::Target::Menu { id: Some(id), action: g::MenuAction::Enable }
                                if id == &row.raw.id)
                        }));
                        assert_eq!(boxes.rect.bottom - boxes.rect.top, 44.);
                        assert!(boxes.compact_reason.is_some());
                        assert!(boxes.button.is_none());
                        assert!(boxes.outside_note.is_none());
                        assert!(row.outside_note.is_none());
                        let detail = v2::detailed_row(
                            row,
                            chrono::DateTime::<chrono::Utc>::from(SystemTime::UNIX_EPOCH),
                        );
                        assert_eq!(
                            detail.outside_note.as_deref(),
                            Some(crate::i18n::static_text("qb 밖에서도 사용 중"))
                        );
                    } else {
                        let note = boxes.outside_note.unwrap();
                        assert!(note.left >= 0. && note.right <= 360.);
                        assert!(note.top >= boxes.line1.bottom && note.bottom <= boxes.rect.bottom);
                        let mut text_style = style(12., false, 16.);
                        text_style.wrap = Wrap::KeepAll;
                        let metrics = renderer
                            .text
                            .layout(
                                row.outside_note.as_deref().unwrap(),
                                bounds(note),
                                text_style,
                            )?
                            .metrics;
                        assert!(!metrics.trimmed);
                        assert!(metrics.required_height <= note.bottom - note.top + 0.1);
                    }
                    let bitmap = unsafe {
                        wic.CreateBitmap(
                            360,
                            800,
                            &GUID_WICPixelFormat32bppPBGRA,
                            WICBitmapCacheOnLoad,
                        )?
                    };
                    let target = unsafe {
                        factory.CreateWicBitmapRenderTarget(
                            &bitmap,
                            &D2D1_RENDER_TARGET_PROPERTIES {
                                pixelFormat: D2D1_PIXEL_FORMAT {
                                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                                },
                                dpiX: 96.,
                                dpiY: 96.,
                                ..Default::default()
                            },
                        )?
                    };
                    let errors = BTreeSet::new();
                    let options = RenderOptions {
                        version: "synthetic",
                        now: SystemTime::UNIX_EPOCH,
                        hover: None,
                        pressed: None,
                        focus: None,
                        core_note: None,
                        last_success: None,
                        errors: &errors,
                        tooltip: None,
                        draw_window_border: false,
                    };
                    let paint = |row: &v2::AccountRow| -> Result<Vec<u8>> {
                        unsafe {
                            target.BeginDraw();
                            target.Clear(Some(&D2D1_COLOR_F {
                                r: 1.,
                                g: 1.,
                                b: 1.,
                                a: 1.,
                            }));
                        }
                        renderer.row(&target, row, boxes, &options, 1.)?;
                        unsafe {
                            target.EndDraw(None, None)?;
                        }
                        let mut pixels = vec![0; 360 * 800 * 4];
                        unsafe {
                            bitmap.CopyPixels(std::ptr::null(), 360 * 4, &mut pixels)?;
                        }
                        Ok(pixels)
                    };
                    let marked = paint(row)?;
                    let mut without_note = row.clone();
                    without_note.outside_note = None;
                    let baseline = paint(&without_note)?;
                    if let Some(note) = boxes.outside_note {
                        let changed =
                            (note.top.ceil() as usize..note.bottom.floor() as usize).any(|y| {
                                let start = (y * 360 + note.left as usize) * 4;
                                let end = (y * 360 + note.right as usize) * 4;
                                marked[start..end] != baseline[start..end]
                            });
                        assert!(
                            changed,
                            "localized outside-use note must actually be drawn by the row renderer"
                        );
                    } else {
                        assert_eq!(
                            marked, baseline,
                            "compact row has no outside-use note paint"
                        );
                        let mut injected_note = row.clone();
                        injected_note.outside_note =
                            Some(crate::i18n::static_text("qb 밖에서도 사용 중").into());
                        assert_eq!(
                            paint(&injected_note)?,
                            baseline,
                            "compact paint must suppress detail-only note even if present"
                        );
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "testkit"))]
mod r19_immutable_metrics_tests {
    use super::*;

    fn nine_account_view() -> v2::View {
        let accounts: Vec<_> = (0..9).map(|i| serde_json::json!({
            "id":format!("r19-metrics-{i}"),
            "provider":if i < 5 { "claude" } else { "codex" },
            "email":format!("synthetic-{i}@example.invalid"),
            "label":format!("Synthetic 계정 {i}"),
            "plan":if i < 5 { "max_20x" } else { "plus" },
            "user_state":"active", "health":{"kind":"ready"},
            "source":{"kind":"oauth"}, "outside_used":true,
            "pool_eligible":true, "eligible_for_new_session":true,
            "allow_credits":false, "credits_in_use":false,
            "observed_at":"2026-10-29T00:00:00Z",
            "windows":[
                {"name":"5h","used_pct":20+i,"reset_at":"2026-10-29T05:00:00Z","status":"allowed"},
                {"name":"7d","used_pct":40+i,"reset_at":"2026-11-05T00:00:00Z","status":"allowed"}
            ]
        })).collect();
        let now: SystemTime = chrono::DateTime::parse_from_rfc3339("2026-10-29T00:00:00Z")
            .unwrap()
            .to_utc()
            .into();
        let view = v2::project(&serde_json::json!({"accounts":accounts}).to_string(), now).unwrap();
        assert_eq!(
            view.sections
                .iter()
                .map(|s| s.rows.len() + s.disabled_rows.len())
                .sum::<usize>(),
            9
        );
        view
    }

    fn presentation(offset: f32) -> g::Presentation {
        let mut p = g::Presentation {
            offset,
            ..Default::default()
        };
        p.expanded.insert("claude".into(), true);
        p.expanded.insert("codex".into(), true);
        p
    }

    // Independent raw-layout oracle: unchanged bounds, font/weight and wrapping.
    // The raw path stays deliberately uncached and is not used by production.
    fn raw_presentation(
        renderer: &Renderer,
        view: &v2::View,
        measured: &g::Presentation,
    ) -> Result<g::Presentation> {
        let mut raw = measured.clone();
        for (key, width) in &mut raw.text_widths {
            let mut fields = key.splitn(3, ':');
            let size: u8 = fields.next().unwrap().parse().unwrap();
            let bold = fields.next().unwrap() == "b";
            let text = fields.next().unwrap();
            let b = bounds(r(0., 0., 65536., 32.));
            let s = style(size as f32, bold, 32.);
            let expected = renderer.text.layout(text, b, s)?.metrics;
            assert_eq!(renderer.text.measure(text, b, s)?, expected);
            *width = expected.natural_width;
        }
        raw.subtitle_lines.clear();
        let mut cases: Vec<(String, f32, f32, bool, bool)> = Vec::new();
        cases.extend(
            view.summaries
                .iter()
                .filter(|s| !s.flyout_forecast.is_empty())
                .map(|s| (s.flyout_forecast.clone(), 270., 65536., false, true)),
        );
        for row in view
            .sections
            .iter()
            .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
        {
            cases.extend(
                g::row_notes(row)
                    .cloned()
                    .map(|s| (s, 328., 65536., false, true)),
            );
            if row.excluded_reason.is_none()
                && let Some(line) = g::visible_inventory(row)
            {
                cases.push((line.to_owned(), 328., 65536., false, true));
            }
            if let Some(s) = &row.outside_note {
                cases.push((s.clone(), 328., 65536., false, true));
            }
            if let Some(s) = g::visible_forecast(row) {
                cases.push((s.to_owned(), 328., 65536., true, true));
            }
        }
        for (text, width, height, bold, at_least_one) in cases {
            let mut s = style(12., bold, 16.);
            s.wrap = Wrap::KeepAll;
            let b = bounds(r(0., 0., width, height));
            let expected = renderer.text.layout(&text, b, s)?.metrics;
            assert_eq!(renderer.text.measure(&text, b, s)?, expected);
            raw.subtitle_lines.insert(
                text,
                if at_least_one {
                    expected.total_lines.max(1)
                } else {
                    expected.total_lines
                },
            );
        }
        assert_eq!(measured.text_widths, raw.text_widths);
        assert_eq!(measured.subtitle_lines, raw.subtitle_lines);
        Ok(raw)
    }

    #[test]
    fn r19_immutable_metrics_nine_account_raw_geometry_and_warm_zero_creations() -> Result<()> {
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || -> Result<()> {
                let mut view = nine_account_view();
                view.summaries[1].flyout_forecast = "09:00 · 2 behind pace".into();
                let first = &mut view.sections[0].rows[0];
                first.forecast_warning = true;
                first.forecast_lines = vec!["5h · 02:10".into()];
                let renderer = Renderer::new(false)?;
                renderer.begin_flyout_phase_stats();
                let mut cold = presentation(0.);
                renderer.measure(&view, &mut cold)?;
                assert!(
                    renderer.flyout_phase_stats().layout_creations > 0,
                    "cold control must really shape text"
                );
                let raw = raw_presentation(&renderer, &view, &cold)?;
                for cap in [240., 480., 800.] {
                    for offset in [0., 72.] {
                        let mut warm = presentation(offset);
                        renderer.begin_flyout_phase_stats();
                        renderer.measure(&view, &mut warm)?;
                        let stats = renderer.flyout_phase_stats();
                        assert_eq!(
                            stats.layout_creations, 0,
                            "unchanged nine-account warm measurement"
                        );
                        assert_eq!(stats.format_creations, 0);
                        let mut reference = raw.clone();
                        reference.offset = offset;
                        let expected = g::Scene::build(&view, reference, cap);
                        let actual = g::Scene::build(&view, warm, cap);
                        let mut cold_at_offset = cold.clone();
                        cold_at_offset.offset = offset;
                        let cold_scene = g::Scene::build(&view, cold_at_offset, cap);
                        // Full structural Debug includes all boxes, targets, IDs,
                        // clip regions and offsets; Scene has no PartialEq.
                        assert_eq!(format!("{actual:#?}"), format!("{expected:#?}"));
                        assert_eq!(format!("{actual:#?}"), format!("{cold_scene:#?}"));
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn r19_immutable_metrics_takeover_and_tooltip_match_raw_and_warm() -> Result<()> {
        let renderer = Renderer::new(false)?;
        let view = nine_account_view();
        let body = format!(
            "Synthetic 원본 경로: C:/{}\n마지막 갱신: 알 수 없음",
            "긴폴더-name/".repeat(6)
        );
        let wrapped = renderer.takeover_wrap(&body)?;
        let mut body_style = style(13., false, 20.);
        body_style.wrap = Wrap::KeepAll;
        let body_metrics = renderer
            .text
            .layout(&wrapped, bounds(r(0., 0., 288., 65536.)), body_style)?
            .metrics;
        let make = || g::Presentation {
            overlay: g::Overlay::TakeoverCard {
                body: body.clone(),
                confirming: true,
                ready: true,
                replace: false,
            },
            ..presentation(0.)
        };
        let mut cold = make();
        renderer.measure(&view, &mut cold)?;
        assert_eq!(cold.credits_body_lines, body_metrics.total_lines.max(1));
        let mut warm = make();
        renderer.begin_flyout_phase_stats();
        renderer.measure(&view, &mut warm)?;
        assert_eq!(renderer.flyout_phase_stats().layout_creations, 0);
        assert_eq!(renderer.flyout_phase_stats().format_creations, 0);
        for cap in [240., 480., 800.] {
            assert_eq!(
                format!("{:#?}", g::Scene::build(&view, cold.clone(), cap)),
                format!("{:#?}", g::Scene::build(&view, warm.clone(), cap))
            );
        }
        for row in view
            .sections
            .iter()
            .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
        {
            let Some(confirm) = &row.menu.credits_enable_confirmation else {
                continue;
            };
            let mut s = style(13., false, 20.);
            s.wrap = Wrap::KeepAll;
            let raw = renderer
                .text
                .layout(&confirm.body, bounds(r(0., 0., 288., 4096.)), s)?
                .metrics;
            let mut p = presentation(0.);
            p.overlay = g::Overlay::CreditsConfirm(row.raw.id.clone());
            renderer.begin_flyout_phase_stats();
            renderer.measure(&view, &mut p)?;
            assert_eq!(p.credits_body_lines, raw.total_lines);
            assert_eq!(renderer.flyout_phase_stats().layout_creations, 0);
            assert_eq!(renderer.flyout_phase_stats().format_creations, 0);
        }
        for width in [160., 360.] {
            let scene = r(0., 0., width, 480.);
            let anchor = r(20., 100., 40., 20.);
            let text = "Synthetic tooltip 긴 한국어 줄과 English words for wrapping";
            let mut s = style(12., false, 16.);
            s.wrap = Wrap::KeepAll;
            let tip_width = (width - 16.).clamp(32., 288.);
            let raw = renderer
                .text
                .layout(text, bounds(r(0., 0., tip_width - 20., 4096.)), s)?
                .metrics;
            let cold = renderer.tooltip(text, anchor, scene)?;
            assert_eq!(
                cold.rect.bottom - cold.rect.top,
                (raw.required_height + 16.).min(464.)
            );
            renderer.begin_flyout_phase_stats();
            let warm = renderer.tooltip(text, anchor, scene)?;
            assert_eq!(cold.rect, warm.rect);
            assert_eq!(cold.text, warm.text);
            assert_eq!(renderer.flyout_phase_stats().layout_creations, 0);
            assert_eq!(renderer.flyout_phase_stats().format_creations, 0);
        }
        Ok(())
    }

    #[test]
    fn r19_excluded_paid_confirmation_keeps_the_full_consent_body() -> Result<()> {
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || -> Result<()> {
                let input = serde_json::json!({"accounts":[{
                    "id":"sample-acct","provider":"codex","plan":"plus",
                    "label":"sample long account name ".repeat(8),
                    "source":{"kind":"oauth"},"user_state":"disabled",
                    "health":{"kind":"ready"},"allow_credits":false
                }]})
                .to_string();
                let view = v2::project(&input, std::time::SystemTime::UNIX_EPOCH).unwrap();
                let row = &view.sections.last().unwrap().disabled_rows[0];
                let confirm = row.menu.credits_enable_confirmation.as_ref().unwrap();
                let mut style = style(13., false, 20.);
                style.wrap = Wrap::KeepAll;
                let renderer = Renderer::new(false)?;
                let expected = renderer
                    .text
                    .layout(&confirm.body, bounds(r(0., 0., 288., 4096.)), style)?
                    .metrics;
                assert!(
                    expected.total_lines > 3,
                    "must exceed the default consent height"
                );
                let mut p = g::Presentation {
                    overlay: g::Overlay::CreditsConfirm(row.raw.id.clone()),
                    ..Default::default()
                };
                renderer.measure(&view, &mut p)?;
                assert_eq!(p.credits_body_lines, expected.total_lines);
                let scene = g::Scene::build(&view, p, 800.);
                assert!(g::h(scene.dialog.as_ref().unwrap().body) >= expected.required_height);
                Ok(())
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod r26_native_metrics_tests {
    use super::*;
    #[test]
    fn r26_native_preview_long_identity_wraps_and_scrolls_without_losing_cancel() -> Result<()> {
        for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
            crate::i18n::with_language(language, || -> Result<()> {
                let view =
                    v2::project("{\"accounts\":[]}", std::time::SystemTime::UNIX_EPOCH).unwrap();
                let renderer = Renderer::new(false)?;
                let body = format!(
                    "{}\n{}\n{}",
                    "synthetic-long-account-name-".repeat(60),
                    "long-email@example.invalid".repeat(60),
                    crate::i18n::static_text(
                        "사용을 확정하면 만료가 가장 빠른 리셋권부터 차감됩니다."
                    )
                );
                for cap in [240., 480., 800.] {
                    let mut p = g::Presentation {
                        overlay: g::Overlay::ResetCredits {
                            id: "synthetic".into(),
                            body: body.clone(),
                            ready: true,
                        },
                        ..Default::default()
                    };
                    renderer.measure(&view, &mut p)?;
                    assert!(p.credits_body_lines > 12);
                    let scene = g::Scene::build(&view, p, cap);
                    let d = scene.dialog.unwrap();
                    assert!(d.body_height > g::h(d.body));
                    assert!(
                        d.buttons.iter().any(
                            |button| button.target == g::Target::CancelDialog && button.enabled
                        )
                    );
                    assert!(
                        d.buttons
                            .iter()
                            .all(|button| button.visual.top >= d.body.bottom
                                && button.visual.bottom <= d.card.bottom)
                    );
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}
