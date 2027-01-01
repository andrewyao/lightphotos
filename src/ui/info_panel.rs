// SPDX-License-Identifier: MIT OR Apache-2.0

//! The right panel's Info page: the focused photo's file size and format on
//! one line, then its file, camera, exposure, date, and location details.

use std::path::Path;

use super::form::{self, Form};
use super::loupe::{
    format_altitude, format_aperture, format_dimensions, format_exposure_bias, format_file_size,
    format_focal_length, format_latitude, format_longitude, format_shutter, maps_url,
};
use super::*;
use crate::decode::image_decode::{Flash, ImageMetadata, WhiteBalance};
use crate::geotag::{ClockSource, GeoSource, GeoTag};

/// One heading and its rows of (label, value). Rows exist only for fields
/// the photo has. `link` is a map URL, shown under the location rows.
pub(super) struct InfoGroup {
    pub title: &'static str,
    pub rows: Vec<(&'static str, String)>,
    pub link: Option<String>,
}

/// The groups to show for `path`, with missing fields and empty groups left
/// out. `meta` is `None` until the background read lands, when only the name
/// is known. `stored` is the location LightPhotos keeps for the photo,
/// shown with where it came from when the file has no GPS of its own.
/// `labels` is what the search index says is in the photo.
fn info_groups(
    path: &Path,
    meta: Option<&ImageMetadata>,
    stored: Option<&GeoTag>,
    labels: &[String],
) -> Vec<InfoGroup> {
    let t = t();
    let name = crate::apple_photos::display_name(path);
    let m = |f: fn(&ImageMetadata) -> Option<String>| meta.and_then(f);
    let (gps, source, clock) = match meta.and_then(|m| m.gps) {
        Some(gps) => (Some(gps), None, None),
        None => match stored.and_then(|s| Some((s.gps()?, s))) {
            Some((gps, s)) => (
                Some(gps),
                Some(source_text(&s.source)),
                Some(clock_text(&s.source)),
            ),
            None => (None, None, None),
        },
    };
    let joined = |list: &[String]| (!list.is_empty()).then(|| list.join(", "));
    let groups = [
        (
            t.info_file,
            vec![
                (t.info_name, name),
                (
                    t.info_dimensions,
                    m(|m| m.source_size.map(|(w, h)| format_dimensions(w, h))),
                ),
                (t.info_modified, m(|m| m.modified.map(date_text))),
            ],
        ),
        (
            t.info_description,
            vec![
                (t.info_title, m(|m| m.credits.title.clone())),
                (t.info_caption, m(|m| m.credits.caption.clone())),
                (
                    t.info_keywords,
                    meta.and_then(|m| joined(&m.credits.keywords)),
                ),
                (
                    t.info_creator,
                    meta.and_then(|m| joined(&m.credits.creators)),
                ),
                (t.info_copyright, m(|m| m.credits.copyright.clone())),
            ],
        ),
        (t.info_search, vec![(t.info_recognized, joined(labels))]),
        (
            t.info_camera,
            vec![
                (t.info_make, m(|m| m.camera_make.clone())),
                (t.info_model, m(|m| m.camera_model.clone())),
                (t.info_lens, m(|m| m.lens_model.clone())),
            ],
        ),
        (
            t.info_exposure,
            vec![
                (t.info_shutter, m(|m| m.exposure_time.map(format_shutter))),
                (t.info_aperture, m(|m| m.f_number.map(format_aperture))),
                (t.info_iso, m(|m| m.iso.map(|iso| iso.to_string()))),
                (
                    t.info_focal_length,
                    m(|m| m.focal_length.map(format_focal_length)),
                ),
                (
                    t.info_exposure_comp,
                    m(|m| m.exposure_bias.map(format_exposure_bias)),
                ),
                (t.info_flash, m(|m| m.flash.map(flash_text))),
                (t.info_white_balance, m(|m| m.white_balance.map(wb_text))),
            ],
        ),
        (
            t.info_date,
            vec![(t.info_captured, m(|m| m.capture_date.map(date_text)))],
        ),
        (
            t.info_location,
            vec![
                (t.info_latitude, gps.map(|g| format_latitude(g.lat))),
                (t.info_longitude, gps.map(|g| format_longitude(g.lon))),
                (
                    t.info_altitude,
                    gps.and_then(|g| g.alt).map(format_altitude),
                ),
                (t.info_location_source, source),
                (t.info_camera_clock, clock),
            ],
        ),
    ];
    groups
        .into_iter()
        .filter_map(|(title, rows)| {
            let rows: Vec<_> = rows
                .into_iter()
                .filter_map(|(label, value)| Some((label, value?)))
                .collect();
            let link = (title == t.info_location)
                .then(|| gps.map(|gps| maps_url(&gps)))
                .flatten();
            (!rows.is_empty()).then_some(InfoGroup { title, rows, link })
        })
        .collect()
}

fn source_text(source: &GeoSource) -> String {
    match source {
        GeoSource::Gpx { file_name, .. } => (t().info_from_gpx)(file_name),
    }
}

/// The camera clock offset a GPX match used, and where it came from when
/// the record says.
fn clock_text(source: &GeoSource) -> String {
    let GeoSource::Gpx {
        camera_minus_utc_s,
        clock,
        ..
    } = source;
    let offset = crate::geotag::format_utc_offset(*camera_minus_utc_s);
    match clock {
        Some(ClockSource::Measured) => (t().info_clock_measured)(&offset),
        Some(ClockSource::Setting) => (t().info_clock_setting)(&offset),
        None => format!("UTC{offset}"),
    }
}

/// File size and format, the ones the photo has, on one line. `None` until
/// the background read lands.
fn summary_line(meta: &ImageMetadata) -> Option<String> {
    let parts: Vec<String> = [meta.file_size.map(format_file_size), meta.format.clone()]
        .into_iter()
        .flatten()
        .collect();
    (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
}

fn date_text(d: crate::decode::image_decode::CaptureDate) -> String {
    (t().capture_date)(d.year, d.month, d.day, d.hour, d.minute)
}

fn flash_text(f: Flash) -> String {
    match f {
        Flash::Fired => t().flash_fired,
        Flash::DidNotFire => t().flash_did_not_fire,
    }
    .to_string()
}

fn wb_text(w: WhiteBalance) -> String {
    match w {
        WhiteBalance::Auto => t().wb_auto,
        WhiteBalance::Manual => t().wb_manual,
    }
    .to_string()
}

/// The Info page, beside the rail. In the Loupe it takes Develop's place and
/// width, as Export does.
pub(super) fn draw_info_panel(ui: &mut egui::Ui, app: &App, in_loupe: bool) {
    let panel = if in_loupe {
        egui::Panel::right("develop")
            .resizable(true)
            .default_size(340.0)
    } else {
        egui::Panel::right("info")
            .resizable(false)
            .default_size(300.0)
    };
    panel.show_inside(ui, |ui| {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                form::page_heading(ui, t().metadata_title, |_| {});
                form::page(ui, |ui| draw_info_page(ui, app));
            });
    });
}

fn draw_info_page(ui: &mut egui::Ui, app: &App) {
    let Some(path) = app.selected_path() else {
        ui.label(egui::RichText::new(t().info_no_selection).weak());
        return;
    };
    let selected = app.selected_path_refs().count();
    if selected > 1 {
        ui.label(egui::RichText::new((t().n_selected)(selected)).strong());
        ui.add_space(4.0);
    }
    let meta = app.current_metadata();
    let form = Form::stacked();
    if let Some(line) = meta.and_then(summary_line) {
        form.section(ui, "", |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(line).strong())
                    .selectable(true)
                    .wrap(),
            );
        });
    }
    if meta.is_none() && crate::apple_photos::is_stub(&path) {
        form.section(ui, "", |ui| form::hint(ui, t().info_in_icloud));
    }
    if app.on_results() {
        if let Some(dir) = path.parent() {
            form.section(ui, "", |ui| {
                form.row(ui, t().info_folder, |ui| {
                    let dir = dir.display().to_string();
                    ui.add(egui::Label::new(dir).selectable(true).wrap());
                });
            });
        }
    }
    for group in &info_groups(&path, meta, app.stored_location(&path), app.photo_labels()) {
        form.section(ui, group.title, |ui| {
            for (label, value) in &group.rows {
                form.row(ui, label, |ui| {
                    ui.add(egui::Label::new(value.as_str()).selectable(true).wrap());
                });
            }
            if let Some(url) = &group.link {
                form.row(ui, "", |ui| {
                    ui.hyperlink_to(t().info_open_in_maps, url);
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::image_decode::Gps;

    fn titles(groups: &[InfoGroup]) -> Vec<&'static str> {
        groups.iter().map(|g| g.title).collect()
    }

    #[test]
    fn before_metadata_arrives_only_the_file_name_shows() {
        let groups = info_groups(Path::new("/p/IMG_1.JPG"), None, None, &[]);
        assert_eq!(titles(&groups), [t().info_file]);
        assert_eq!(groups[0].rows, [(t().info_name, "IMG_1.JPG".to_string())]);
    }

    #[test]
    fn size_and_format_share_one_line() {
        assert_eq!(summary_line(&ImageMetadata::default()), None);
        let meta = ImageMetadata {
            file_size: Some(2048),
            format: Some("JPEG".into()),
            ..Default::default()
        };
        assert_eq!(
            summary_line(&meta).unwrap(),
            format!("{} \u{b7} JPEG", format_file_size(2048))
        );
        let meta = ImageMetadata {
            format: Some("JPEG".into()),
            ..Default::default()
        };
        assert_eq!(
            summary_line(&meta).unwrap(),
            "JPEG",
            "a missing file size leaves no gap"
        );
    }

    #[test]
    fn the_dimensions_have_their_own_row_under_file() {
        let meta = ImageMetadata {
            source_size: Some((6000, 4000)),
            ..Default::default()
        };
        let groups = info_groups(Path::new("/p/IMG_1.JPG"), Some(&meta), None, &[]);
        assert_eq!(
            groups[0].rows,
            [
                (t().info_name, "IMG_1.JPG".to_string()),
                (t().info_dimensions, format_dimensions(6000, 4000)),
            ]
        );
    }

    #[test]
    fn missing_fields_and_empty_groups_are_hidden() {
        let meta = ImageMetadata {
            iso: Some(200),
            flash: Some(Flash::DidNotFire),
            ..Default::default()
        };
        let groups = info_groups(Path::new("a.jpg"), Some(&meta), None, &[]);
        assert_eq!(titles(&groups), [t().info_file, t().info_exposure]);
        assert_eq!(
            groups[1].rows,
            [
                (t().info_iso, "200".to_string()),
                (t().info_flash, t().flash_did_not_fire.to_string()),
            ]
        );
    }

    #[test]
    fn credits_and_labels_have_groups_of_their_own() {
        let meta = ImageMetadata {
            credits: crate::decode::image_decode::Credits {
                caption: Some("Harbour".into()),
                keywords: vec!["boat".into(), "sea".into()],
                creators: vec!["Ann".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let labels = ["water".to_string(), "palm tree".to_string()];
        let groups = info_groups(Path::new("a.jpg"), Some(&meta), None, &labels);
        assert_eq!(
            titles(&groups),
            [t().info_file, t().info_description, t().info_search]
        );
        assert_eq!(
            groups[1].rows,
            [
                (t().info_caption, "Harbour".to_string()),
                (t().info_keywords, "boat, sea".to_string()),
                (t().info_creator, "Ann".to_string()),
            ]
        );
        assert_eq!(
            groups[2].rows,
            [(t().info_recognized, "water, palm tree".to_string())]
        );
    }

    #[test]
    fn location_rows_follow_the_gps_fix() {
        let with_alt = ImageMetadata {
            gps: Some(Gps {
                lat: 37.5,
                lon: -122.25,
                alt: Some(7.0),
            }),
            ..Default::default()
        };
        let groups = info_groups(Path::new("a.jpg"), Some(&with_alt), None, &[]);
        let location = groups
            .iter()
            .find(|g| g.title == t().info_location)
            .unwrap();
        assert_eq!(
            location.rows,
            [
                (t().info_latitude, "37.50000\u{b0} N".to_string()),
                (t().info_longitude, "122.25000\u{b0} W".to_string()),
                (t().info_altitude, "7 m".to_string()),
            ]
        );
        assert_eq!(
            location.link.as_deref(),
            Some("https://www.google.com/maps/search/?api=1&query=37.500000,-122.250000")
        );

        let no_alt = ImageMetadata {
            gps: Some(Gps {
                lat: 1.0,
                lon: 2.0,
                alt: None,
            }),
            ..Default::default()
        };
        let groups = info_groups(Path::new("a.jpg"), Some(&no_alt), None, &[]);
        let location = groups
            .iter()
            .find(|g| g.title == t().info_location)
            .unwrap();
        assert_eq!(
            location.rows.len(),
            2,
            "no altitude row without an altitude"
        );
    }

    #[test]
    fn a_stored_location_shows_with_its_source_unless_the_file_has_gps() {
        let stored = GeoTag {
            lat: 35.5,
            lon: 139.25,
            alt: None,
            source: GeoSource::Gpx {
                file_name: "2026-11-08.gpx".into(),
                camera_minus_utc_s: 32400,
                clock: None,
            },
        };
        let location = |groups: Vec<InfoGroup>| {
            groups
                .into_iter()
                .find(|g| g.title == t().info_location)
                .map(|g| (g.rows, g.link))
        };
        let no_gps = ImageMetadata::default();
        let (rows, link) = location(info_groups(
            Path::new("a.jpg"),
            Some(&no_gps),
            Some(&stored),
            &[],
        ))
        .unwrap();
        assert_eq!(
            rows,
            [
                (t().info_latitude, "35.50000\u{b0} N".to_string()),
                (t().info_longitude, "139.25000\u{b0} E".to_string()),
                (
                    t().info_location_source,
                    "GPX \u{b7} 2026-11-08.gpx".to_string()
                ),
                (t().info_camera_clock, "UTC+09:00".to_string()),
            ]
        );
        for (clock, text) in [
            (ClockSource::Measured, (t().info_clock_measured)("+09:00")),
            (ClockSource::Setting, (t().info_clock_setting)("+09:00")),
        ] {
            let mut tagged = stored.clone();
            tagged.source = GeoSource::Gpx {
                file_name: "2026-11-08.gpx".into(),
                camera_minus_utc_s: 32400,
                clock: Some(clock),
            };
            let (rows, _) = location(info_groups(
                Path::new("a.jpg"),
                Some(&no_gps),
                Some(&tagged),
                &[],
            ))
            .unwrap();
            assert_eq!(rows.last(), Some(&(t().info_camera_clock, text)));
        }
        assert!(link.is_some_and(|l| l.contains("35.500000,139.250000")));

        let file_gps = ImageMetadata {
            gps: Some(Gps {
                lat: 1.0,
                lon: 2.0,
                alt: None,
            }),
            ..Default::default()
        };
        let (rows, _) = location(info_groups(
            Path::new("a.jpg"),
            Some(&file_gps),
            Some(&stored),
            &[],
        ))
        .unwrap();
        assert_eq!(rows.len(), 2, "the file's GPS wins, with no source row");
        assert!(rows[0].1.starts_with("1.0"), "{rows:?}");
    }
}
