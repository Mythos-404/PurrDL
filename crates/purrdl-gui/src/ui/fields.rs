use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme, StyledExt};
use gpui_kit::*;

pub(super) fn field(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    div()
        .v_flex()
        .gap_1()
        .min_w_0()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(control)
}

pub(super) fn section_card(title: &'static str, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .v_flex()
        .w_full()
        .flex_shrink_0()
        .gap_3()
        .p_4()
        .rounded(px(10.0))
        .bg(theme.secondary.opacity(0.4))
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .text_sm()
                .font_semibold()
                .text_color(theme.foreground)
                .child(title),
        )
}

pub(super) fn directory_input(input: &Entity<InputState>) -> Div {
    let row = div()
        .h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .child(div().flex_1().min_w_0().child(Input::new(input)));
    #[cfg(windows)]
    let row = {
        use gpui_kit::assets::IconName;
        use gpui_kit::component::button::{Button, ButtonVariants};
        use gpui_kit::component::{Icon, Sizable};
        use std::path::Path;
        let input = input.clone();
        row.child(
            Button::new(("browse-directory", input.entity_id()))
                .ghost()
                .small()
                .icon(Icon::new(IconName::FolderOpen))
                .label("浏览")
                .on_click(move |_, window, cx| {
                    let value = input.read(cx).value();
                    let initial = (!value.trim().is_empty()).then(|| Path::new(value.trim()));
                    if let Some(dir) = crate::win32_window::pick_folder(initial) {
                        input.update(cx, |s, cx| {
                            s.set_value(dir.to_string_lossy().into_owned(), window, cx)
                        });
                    }
                }),
        )
    };
    row
}

// A CLI/RPC client can set exact bytes/s. Preserve them across an unrelated settings edit.
pub(super) fn format_kbps(bps: u64) -> String {
    let whole = bps / 1024;
    let remainder = bps % 1024;
    if remainder == 0 {
        return whole.to_string();
    }
    // Four fractional KB digits are enough to round back to the original byte.
    let fraction = (remainder * 10_000 + 512) / 1024;
    format!("{whole}.{fraction:04}")
        .trim_end_matches('0')
        .to_owned()
}

pub(super) fn parse_kbps(value: &str) -> Result<u64, String> {
    let invalid = "限速请输入有效的非负数 (KB/s)";
    let raw = value.trim();
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    let bytes = whole
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(1024))
        .ok_or(invalid)?;
    if fraction.is_empty() {
        return Ok(bytes);
    }
    if !fraction.bytes().all(|c| c.is_ascii_digit()) {
        return Err(invalid.into());
    }
    let extra = format!("0.{fraction}")
        .parse::<f64>()
        .map_err(|_| invalid)?
        * 1024.0;
    bytes
        .checked_add(extra.round() as u64)
        .ok_or_else(|| invalid.into())
}

#[cfg(test)]
mod tests {
    use super::{format_kbps, parse_kbps};

    #[test]
    fn kbps_roundtrips_byte_limits_and_rejects_overflow() {
        for bps in (0..=2048).chain([123456, u64::MAX]) {
            assert_eq!(parse_kbps(&format_kbps(bps)).unwrap(), bps);
        }
        assert_eq!(parse_kbps(" 1.5 ").unwrap(), 1536);
        for invalid in ["", "-1", "NaN", "0.0.1", "18446744073709551615"] {
            assert!(parse_kbps(invalid).is_err());
        }
    }
}
