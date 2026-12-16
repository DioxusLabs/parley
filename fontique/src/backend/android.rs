// Copyright 2024 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{
    boxed::Box,
    str::FromStr,
    string::{String, ToString},
    sync::Arc,
    vec,
    vec::Vec,
};
use std::path::{Path, PathBuf};

use hashbrown::HashMap;
use read_fonts::types::Tag;
use roxmltree::{Document, Node};

use crate::{FontInfoOverride, FontStyle, FontWeight, SourceKind};

use super::{
    FallbackKey, FamilyId, FamilyInfo, FamilyNameMap, FontInfo, GenericFamily, GenericFamilyMap,
    Language, Script, scan,
};

// TODO: system-ui should map to `variant="compact"` in some scripts during fallback resolution.
const DEFAULT_GENERIC_FAMILIES: &[(GenericFamily, &[&str])] = &[
    (
        GenericFamily::SansSerif,
        &["sans-serif", "Roboto Flex", "Roboto", "Noto Sans"],
    ),
    (GenericFamily::Serif, &["serif", "Noto Serif"]),
    (GenericFamily::Monospace, &["monospace", "Droid Sans Mono"]),
    (GenericFamily::Cursive, &["cursive", "Dancing Script"]),
    (GenericFamily::Fantasy, &["Noto Serif"]),
    (
        GenericFamily::SystemUi,
        &["sans-serif", "Roboto Flex", "Roboto", "Noto Sans"],
    ),
    (GenericFamily::Emoji, &["Noto Color Emoji"]),
    (GenericFamily::Math, &["Noto Sans Math", "Noto Sans"]),
];

pub(crate) struct SystemFonts {
    pub(crate) name_map: Arc<FamilyNameMap>,
    pub(crate) generic_families: Arc<GenericFamilyMap>,
    family_map: HashMap<FamilyId, FamilyInfo>,
    locale_fallback: Box<[(Language, FamilyId)]>,
    script_fallback: Box<[(Script, FamilyId)]>,
}

impl SystemFonts {
    pub(crate) fn new() -> Self {
        let android_root: String = std::env::var("ANDROID_ROOT").unwrap_or("/system".to_string());
        let android_root = Path::new(&android_root);
        let fonts_dir = android_root.join("fonts");
        let scanned = scan::ScannedCollection::from_paths([&fonts_dir], 8);
        let config = std::fs::read_to_string(android_root.join("etc/fonts.xml")).ok();
        Self::from_config(scanned, &fonts_dir, config.as_deref())
    }

    fn from_config(
        scanned: scan::ScannedCollection,
        fonts_dir: &Path,
        config: Option<&str>,
    ) -> Self {
        let scan::ScannedCollection {
            family_names: mut name_map,
            families: mut family_map,
            postscript_names,
            ..
        } = scanned;

        let mut locale_fallback = vec![];
        let mut script_fallback = vec![];

        if let Some(config) = config
            && let Ok(doc) = Document::parse(config)
        {
            let root = doc.root_element();
            if root.tag_name().name() == "familyset"
                || root
                    .attribute("version")
                    .is_some_and(|v| usize::from_str(v).is_ok_and(|x| x >= 21))
            {
                let fonts_by_file: HashMap<_, _> = family_map
                    .values()
                    .flat_map(|family| family.fonts())
                    .filter_map(|font| match font.source().kind() {
                        SourceKind::Path(path) => {
                            Some(((path.to_path_buf(), font.index()), font.clone()))
                        }
                        SourceKind::Memory(_) => None,
                    })
                    .collect();

                for child in root.children() {
                    match child.tag_name().name() {
                        "alias" => {
                            if let Some((name, to)) =
                                child.attribute("name").zip(child.attribute("to"))
                            {
                                if child.attribute("weight").is_some() {
                                    // weight aliases are an Android quirk and are not in­
                                    // teresting for use cases other than Android legacy.
                                    continue;
                                }
                                let to_n = name_map.get_or_insert(to);
                                name_map.add_alias(to_n.id(), name);
                            }
                        }
                        "family" => {
                            if let Some(name) = child.attribute("name") {
                                let fonts: Vec<_> = child
                                    .children()
                                    .filter(|node| node.has_tag_name("font"))
                                    .filter_map(|node| {
                                        configured_font(node, fonts_dir, &fonts_by_file)
                                    })
                                    .collect();
                                if !fonts.is_empty() {
                                    let name = name_map.get_or_insert(name);
                                    family_map.insert(name.id(), FamilyInfo::new(name, fonts));
                                }
                            } else if let Some(langs) = child
                                .attribute("lang")
                                .map(|s| s.split(',').collect::<Vec<&str>>())
                            {
                                let (_has_for, hasnt_for): (Vec<Node<'_, '_>>, Vec<Node<'_, '_>>) =
                                    child
                                        .children()
                                        .partition(|c| c.attribute("fallbackFor").is_some());
                                {
                                    // general fallback families
                                    let (ps_named, _ps_unnamed): (
                                        Vec<Node<'_, '_>>,
                                        Vec<Node<'_, '_>>,
                                    ) = hasnt_for
                                        .iter()
                                        .partition(|c| c.attribute("postScriptName").is_some());

                                    if let Some(family) = ps_named.iter().find_map(|x| {
                                        postscript_names.get(x.attribute("postScriptName").unwrap())
                                    }) {
                                        for lang in langs {
                                            if let Some(scr) = lang.strip_prefix("und-") {
                                                // Undefined lang for script-only fallbacks
                                                script_fallback.push((
                                                    scr.parse().unwrap_or(Script::UNKNOWN),
                                                    *family,
                                                ));
                                            } else if let Ok(locale) = Language::parse(lang) {
                                                if let Some(scr) = locale
                                                    .script()
                                                    .and_then(|s| s.parse::<Script>().ok())
                                                {
                                                    // Also fallback for the script on its own
                                                    script_fallback.push((scr, *family));
                                                    if Script::from_bytes(*b"Hant") == scr {
                                                        // This works around ambiguous han char­
                                                        // acters going unmapped with current
                                                        // fallback code. This should be done in
                                                        // a locale-dependent manner, since that
                                                        // is the norm.
                                                        script_fallback.push((
                                                            Script::from_bytes(*b"Hani"),
                                                            *family,
                                                        ));
                                                    }
                                                }
                                                locale_fallback.push((locale, *family));
                                            }
                                        }
                                    }

                                    // TODO: handle mapping to family names from file names
                                    //       when postScriptName is unavailable.
                                }

                                // family-specific fallback families, currently unimplemented
                                // because it requires a GenericFamily to be plumbed through
                                // the `RangedStyle` `font_stack` from `resolve` where it is
                                // currently thrown away.
                                {}
                            }
                            // TODO: interpret variant="compact" without fallbackFor as a
                            //       fallback for system-ui, as falling back to a
                            //       variant="elegant" for system-ui can mess up a layout
                            //       in some scripts.
                        }
                        _ => {}
                    }
                }
            }
        }

        let mut generic_families = GenericFamilyMap::default();
        for (family, names) in DEFAULT_GENERIC_FAMILIES {
            generic_families.set(
                *family,
                names
                    .iter()
                    .filter_map(|name| name_map.get(name))
                    .map(|name| name.id())
                    .filter(|id| family_map.contains_key(id)),
            );
        }

        Self {
            name_map: Arc::new(name_map),
            generic_families: Arc::new(generic_families),
            family_map,
            locale_fallback: locale_fallback.into(),
            script_fallback: script_fallback.into(),
        }
    }

    pub(crate) fn family(&self, id: FamilyId) -> Option<FamilyInfo> {
        self.family_map.get(&id).cloned()
    }

    pub(crate) fn fallback(&self, key: impl Into<FallbackKey>) -> Option<FamilyId> {
        let key: FallbackKey = key.into();
        let script = key.script();

        key.locale()
            .and_then(|locale| {
                self.locale_fallback
                    .iter()
                    .find(|(other, _)| locale == *other)
                    .map(|(_, fid)| *fid)
            })
            .or_else(|| {
                self.script_fallback
                    .iter()
                    .find(|(s, _)| script == *s)
                    .map(|(_, fid)| *fid)
            })
            .or_else(|| {
                self.generic_families
                    .get(GenericFamily::SansSerif)
                    .first()
                    .copied()
            })
    }
}

fn configured_font(
    node: Node<'_, '_>,
    fonts_dir: &Path,
    fonts_by_file: &HashMap<(PathBuf, u32), FontInfo>,
) -> Option<FontInfo> {
    let filename = node.text()?.trim();
    if filename.is_empty() {
        return None;
    }
    let index = node.attribute("index").unwrap_or("0").parse().ok()?;
    let mut font = fonts_by_file
        .get(&(fonts_dir.join(filename), index))?
        .clone();
    let weight = node
        .attribute("weight")
        .and_then(parse_finite)
        .map(FontWeight::new);
    let style = match node.attribute("style") {
        Some("normal") => Some(FontStyle::Normal),
        Some("italic") => Some(FontStyle::Italic),
        _ => None,
    };
    let axes: Vec<_> = node
        .children()
        .filter(|node| node.has_tag_name("axis"))
        .filter_map(|axis| {
            let tag: &[u8; 4] = axis.attribute("tag")?.as_bytes().try_into().ok()?;
            if !tag.is_ascii() {
                return None;
            }
            Some((Tag::new(tag), parse_finite(axis.attribute("stylevalue")?)?))
        })
        .collect();
    font.apply_override(&FontInfoOverride {
        weight,
        style,
        axes: Some(&axes),
        ..Default::default()
    });
    Some(font)
}

fn parse_finite(value: &str) -> Option<f32> {
    value.parse::<f32>().ok().filter(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;
    use read_fonts::FontRef;

    fn scanned_fonts() -> scan::ScannedCollection {
        let mut scanned = scan::ScannedCollection::default();
        let source = scanned
            .data_paths
            .get_or_insert(Path::new("/system/fonts/Example.ttc"));
        let regular = FontRef::new(include_bytes!(
            "../../../parley_dev/assets/fonts/roboto_fonts/Roboto-Regular.ttf"
        ))
        .unwrap();
        let variable = FontRef::new(include_bytes!(
            "../../../parley_dev/assets/fonts/roboto_fonts/RobotoFlex-VariableFont.ttf"
        ))
        .unwrap();
        let name = scanned.family_names.get_or_insert("Droid Sans Mono");
        scanned.families.insert(
            name.id(),
            FamilyInfo::new(
                name,
                [
                    FontInfo::from_font_ref(&regular, source.clone(), 0).unwrap(),
                    FontInfo::from_font_ref(&variable, source, 1).unwrap(),
                ],
            ),
        );
        scanned
    }

    #[test]
    fn configured_family_uses_face_indices_and_overrides() {
        let config = r#"
            <familyset>
                <alias name="monaco" to="monospace"/>
                <alias name="serif" to="monospace"/>
                <family name="monospace">
                    <font weight="350" style="normal"> Example.ttc </font>
                    <font weight="650" style="italic" index="1">Example.ttc
                        <axis tag="wght" stylevalue="650"/>
                        <axis tag="wdth" stylevalue="NaN"/>
                        <axis tag="ops" stylevalue="32"/>
                    </font>
                </family>
            </familyset>
        "#;
        let system =
            SystemFonts::from_config(scanned_fonts(), Path::new("/system/fonts"), Some(config));
        let id = system.name_map.get("monospace").unwrap().id();
        assert_eq!(system.name_map.get("monaco").unwrap().id(), id);
        let family = system.family(id).unwrap();
        let [regular, variable] = family.fonts() else {
            panic!("expected two configured faces");
        };
        assert_eq!(regular.index(), 0);
        assert_eq!(regular.style(), FontStyle::Normal);
        assert_eq!(regular.weight(), FontWeight::new(350.0));
        assert_eq!(variable.index(), 1);
        assert_eq!(variable.style(), FontStyle::Italic);
        assert_eq!(variable.weight(), FontWeight::new(650.0));

        let fallback = system.name_map.get("Droid Sans Mono").unwrap().id();
        let fallback_family = system.family(fallback).unwrap();
        let axis_default = |font: &FontInfo, tag| {
            font.axes()
                .iter()
                .find(|axis| axis.tag == tag)
                .unwrap()
                .default
        };
        assert_eq!(axis_default(variable, Tag::new(b"wght")), 650.0);
        assert_ne!(
            axis_default(&fallback_family.fonts()[1], Tag::new(b"wght")),
            650.0
        );
        let width = Tag::new(b"wdth");
        assert_eq!(
            axis_default(variable, width),
            axis_default(&fallback_family.fonts()[1], width)
        );
        assert_eq!(
            system.generic_families.get(GenericFamily::Monospace),
            &[id, fallback]
        );
        assert_eq!(system.generic_families.get(GenericFamily::Serif), &[id]);
    }

    #[test]
    fn empty_and_unresolvable_families_do_not_displace_fallbacks() {
        let config = r#"
            <familyset>
                <alias name="monospace" to="missing"/>
                <family name="missing">
                    <font>NotScanned.ttf</font>
                    <font index="invalid">Example.ttc</font>
                    <font index="2">Example.ttc</font>
                    <font> </font>
                    <ignored>Example.ttc</ignored>
                </family>
                <family name="empty"/>
                <family name="Droid Sans Mono"><font>NotScanned.ttf</font></family>
            </familyset>
        "#;
        let system =
            SystemFonts::from_config(scanned_fonts(), Path::new("/system/fonts"), Some(config));
        let alias = system.name_map.get("monospace").unwrap().id();
        assert!(system.family(alias).is_none());
        assert!(system.name_map.get("empty").is_none());
        let fallback = system.name_map.get("Droid Sans Mono").unwrap().id();
        assert_eq!(system.family(fallback).unwrap().fonts().len(), 2);
        assert_eq!(
            system.generic_families.get(GenericFamily::Monospace),
            &[fallback]
        );
    }

    #[test]
    fn missing_or_invalid_xml_keeps_scanned_fallbacks() {
        for config in [None, Some("<familyset>")] {
            let system =
                SystemFonts::from_config(scanned_fonts(), Path::new("/system/fonts"), config);
            let fallback = system.name_map.get("Droid Sans Mono").unwrap().id();
            assert_eq!(
                system.generic_families.get(GenericFamily::Monospace),
                &[fallback]
            );
        }
    }
}
