//! Font families available to the current Windows user, with their localized names.

use std::collections::BTreeMap;

use serde::Serialize;
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};

#[derive(Serialize)]
pub struct FontFamily {
    pub name: String,
    pub names: BTreeMap<String, String>,
}

pub fn installed() -> windows::core::Result<Vec<FontFamily>> {
    // SAFETY: DirectWrite returns COM interfaces owned by their Rust wrappers. Localized
    // string buffers below include the trailing NUL and use indexes from the same collection.
    unsafe {
        let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut collection = None;
        factory.GetSystemFontCollection(&mut collection, true)?;
        let collection = collection.ok_or_else(windows::core::Error::empty)?;
        let mut families = BTreeMap::new();
        for index in 0..collection.GetFontFamilyCount() {
            let family = collection.GetFontFamily(index)?;
            // Wingdings and its like have pictures where the letters are: the interface would be unreadable.
            if family.GetFont(0).is_ok_and(|font| font.IsSymbolFont().as_bool()) {
                continue;
            }
            let strings = family.GetFamilyNames()?;
            let mut names = BTreeMap::new();
            for i in 0..strings.GetCount() {
                let mut locale = vec![0; strings.GetLocaleNameLength(i)? as usize + 1];
                let mut name = vec![0; strings.GetStringLength(i)? as usize + 1];
                strings.GetLocaleName(i, &mut locale)?;
                strings.GetString(i, &mut name)?;
                let locale = String::from_utf16_lossy(&locale[..locale.len() - 1]).to_ascii_lowercase();
                let name = String::from_utf16_lossy(&name[..name.len() - 1]);
                if !name.is_empty() {
                    names.insert(locale, name);
                }
            }
            if let Some(name) = names.get("en-us").or_else(|| names.values().next()).cloned() {
                families.entry(name).or_insert_with(BTreeMap::new).extend(names);
            }
        }
        Ok(families.into_iter().map(|(name, names)| FontFamily { name, names }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_installed_families_with_usable_names() {
        let fonts = installed().unwrap();
        assert!(!fonts.is_empty());
        assert!(fonts.iter().any(|font| font.name == "Segoe UI"));
        assert!(!fonts.iter().any(|font| ["Wingdings", "Webdings", "Symbol", "Marlett"].contains(&font.name.as_str())));
        assert!(fonts.windows(2).all(|pair| pair[0].name < pair[1].name));
        assert!(fonts.iter().all(|font| font.names.values().any(|name| name == &font.name)));
    }
}
