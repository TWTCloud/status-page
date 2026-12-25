use super::super::Locale;
use crate::error::{invalid, Error};
use crate::store::pages::{FooterLink, Locale as PageLocale, PageFields, Visibility};
use serde::de::{value, DeserializeOwned};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Fields {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub visibility: String,
    pub locale: String,
    pub accent_color: String,
    pub bar_style: String,
    pub layout: String,
    pub theme: String,
    pub powered_by: Option<String>,
    pub github_link: Option<String>,
    footer_add: Option<String>,
    footer_remove: Option<usize>,
    #[serde(flatten)]
    footer: BTreeMap<String, String>,
}

impl Fields {
    pub fn new(locale: Locale) -> Self {
        Self {
            locale: locale.code().into(),
            visibility: "public".into(),
            powered_by: Some("true".into()),
            github_link: Some("true".into()),
            ..Self::default()
        }
    }

    pub fn from_page(fields: &PageFields) -> Self {
        let mut form = Self {
            slug: fields.slug.clone(),
            title: fields.title.clone(),
            description: fields.description.clone(),
            visibility: visibility_code(fields.visibility).into(),
            locale: locale_code(fields.locale).into(),
            accent_color: fields.accent_color.clone().unwrap_or_default(),
            bar_style: fields.bar_style.as_str().into(),
            layout: fields.layout.as_str().into(),
            theme: fields.theme.as_str().into(),
            powered_by: fields.powered_by.then(|| "true".into()),
            github_link: fields.github_link.then(|| "true".into()),
            ..Self::default()
        };
        form.set_links(fields.footer_links.iter().cloned());
        form
    }

    fn set_links(&mut self, links: impl IntoIterator<Item = FooterLink>) {
        self.footer.clear();
        for (index, link) in links.into_iter().enumerate() {
            self.footer.insert(format!("footer_label_{index}"), link.label);
            self.footer.insert(format!("footer_url_{index}"), link.url);
        }
    }

    pub fn links(&self) -> Vec<FooterLink> {
        let mut links = BTreeMap::<usize, (String, String)>::new();
        for (key, value) in &self.footer {
            if let Some(index) = footer_index(key, "footer_label_") {
                links.entry(index).or_default().0.clone_from(value);
            } else if let Some(index) = footer_index(key, "footer_url_") {
                links.entry(index).or_default().1.clone_from(value);
            }
        }
        links.into_values().map(|(label, url)| FooterLink { label, url }).collect()
    }

    /// Add and remove controls work as guarded form round trips without saving.
    pub fn change_links(&mut self) -> Option<String> {
        let mut links = self.links();
        if self.footer_add.is_some() {
            let index = links.len();
            links.push(FooterLink { label: String::new(), url: String::new() });
            self.set_links(links);
            return Some(format!("footer-label-{index}"));
        }
        if let Some(index) = self.footer_remove {
            if index < links.len() {
                links.remove(index);
            }
            self.set_links(links);
            return Some("footer-add".into());
        }
        None
    }

    pub fn page_fields(&self) -> Result<PageFields, Error> {
        let visibility = match self.visibility.as_str() {
            "public" => Visibility::Public,
            "unlisted" => Visibility::Unlisted,
            _ => return Err(invalid("visibility")),
        };
        let locale = match self.locale.as_str() {
            "en" => PageLocale::En,
            "fr" => PageLocale::Fr,
            _ => return Err(invalid("locale")),
        };
        if self.title.trim().is_empty() {
            return Err(invalid("title"));
        }
        Ok(PageFields {
            slug: self.slug.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            visibility,
            locale,
            logo_url: None,
            favicon_url: None,
            accent_color: optional(&self.accent_color),
            footer_links: self.links().into_iter().filter(|link| !link.label.is_empty() || !link.url.is_empty()).collect(),
            bar_style: choice("bar_style", &self.bar_style)?,
            layout: choice("layout", &self.layout)?,
            theme: choice("theme", &self.theme)?,
            powered_by: self.powered_by.is_some(),
            github_link: self.github_link.is_some(),
        })
    }
}

/// A new page starts without a choice and gets the default.
fn choice<T: Default + DeserializeOwned>(field: &'static str, value: &str) -> Result<T, Error> {
    if value.is_empty() {
        return Ok(T::default());
    }
    T::deserialize(value::StrDeserializer::<value::Error>::new(value)).map_err(|_| invalid(field))
}

fn footer_index(key: &str, prefix: &str) -> Option<usize> {
    let index = key.strip_prefix(prefix)?;
    if index.is_empty() || (index.len() > 1 && index.starts_with('0')) || !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    index.parse().ok()
}

fn optional(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

pub(super) fn visibility_code(value: Visibility) -> &'static str {
    match value {
        Visibility::Public => "public",
        Visibility::Unlisted => "unlisted",
    }
}

pub(super) fn locale_code(value: PageLocale) -> &'static str {
    match value {
        PageLocale::En => "en",
        PageLocale::Fr => "fr",
    }
}
