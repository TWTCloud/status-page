use super::port::{Document, EmbedState};
use super::xml::escape;
use crate::store::pages::Locale;

#[derive(Clone, Copy)]
pub(super) enum Badge {
    Status,
    Uptime,
    ResponseTime,
}

impl Badge {
    pub(super) fn from_file(file: &str) -> Option<Self> {
        match file {
            "status.svg" => Some(Self::Status),
            "uptime.svg" => Some(Self::Uptime),
            "response-time.svg" => Some(Self::ResponseTime),
            _ => None,
        }
    }

    pub(super) fn document(self, state: &EmbedState, locale: Locale) -> Document {
        let (uptime, response_time, unavailable, delayed) = match locale {
            Locale::En => ("Uptime", "Response time", "Unavailable", "Data delayed"),
            Locale::Fr => ("Disponibilité", "Temps de réponse", "Indisponible", "Données retardées"),
        };
        let (label, value, color) = match self {
            Self::Status => (
                state.name.as_str(),
                if state.data_delayed {
                    format!("{} · {delayed}", state.label)
                } else {
                    state.label.clone()
                },
                Some(badge_color(&state.color)),
            ),
            Self::Uptime => (
                uptime,
                state
                    .uptime_percent
                    .map_or_else(|| unavailable.into(), |percent| percentage(percent, locale)),
                None,
            ),
            Self::ResponseTime => (
                response_time,
                state
                    .response_time_ms
                    .map_or_else(|| unavailable.into(), |ms| format!("{ms} ms")),
                None,
            ),
        };
        let divider = text_width(label) + 22;
        let value_x = divider + if color.is_some() { 23 } else { 11 };
        let width = value_x + text_width(&value) + 11;
        let dot = color.map_or_else(String::new, |color| {
            let x = divider + 13;
            format!(r#"<circle cx="{x}" cy="16" r="3" fill="{color}"/>"#)
        });
        let label = escape(label);
        let value = escape(&value);
        let outline = width - 1;
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="32" viewBox="0 0 {width} 32" role="img" aria-labelledby="badge-title">
<title id="badge-title">{label}: {value}</title>
<style>
  .outline {{ fill: #fff; stroke: #dadeda; }}
  .divider {{ stroke: #e4e6e3; }}
  .label {{ fill: #494f4a; }}
  .value {{ fill: #424942; font-weight: 600; }}
  @media (prefers-color-scheme: dark) {{
    .outline {{ fill: #1e1e1e; stroke: #4c4c4c; }}
    .divider {{ stroke: #383b38; }}
    .label {{ fill: #c4c9c4; }}
    .value {{ fill: #d9ded9; }}
  }}
</style>
<rect class="outline" x=".5" y=".5" width="{outline}" height="31" rx="6"/>
<path class="divider" d="M{divider}.5 7v18"/>
<g font-family="-apple-system, Segoe UI, Roboto, Helvetica Neue, Arial, sans-serif" font-size="12">
  <text class="label" x="11" y="20">{label}</text>
  {dot}<text class="value" x="{value_x}" y="20">{value}</text>
</g>
</svg>"#
        );
        Document {
            content_type: "image/svg+xml",
            bytes: svg.into_bytes(),
        }
    }
}

fn badge_color(color: &str) -> &str {
    if color
        .strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        color
    } else {
        "#767d77"
    }
}

fn percentage(percent: f64, locale: Locale) -> String {
    match locale {
        Locale::En => format!("{percent:.2}%"),
        Locale::Fr => format!("{} %", format!("{percent:.2}").replace('.', ",")),
    }
}

fn text_width(text: &str) -> usize {
    // Leave room for non-Latin glyphs and fonts with wide characters.
    text.chars()
        .map(|ch| {
            if ch.len_utf8() >= 3 || matches!(ch, 'M' | 'W') {
                12
            } else {
                8
            }
        })
        .sum()
}
