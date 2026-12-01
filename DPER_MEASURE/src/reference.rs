//! Import des plans de référence, extraction locale de cotes et comparaison indicative.
use crate::{
    dper_metrology::{classify_interval, ConformityStatus, Tolerance},
    geometry::{self, Measurement, Tool},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_PDF_PAGES: usize = 20;
const MAX_REFERENCE_DIMENSIONS: usize = 1_000;
const OCR_MAX_EDGE: u32 = 4000;
const REPORT_MAX_EDGE: u32 = 2200;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReferenceDocument {
    #[serde(default)]
    pub source_file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_fingerprint: Option<String>,
    #[serde(default)]
    pub source_name: String,
    #[serde(default)]
    pub extracted_text: String,
    #[serde(default)]
    pub dimensions: Vec<ReferenceDimension>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReferenceDimension {
    pub id: String,
    pub label: String,
    pub nominal_mm: f64,
    #[serde(default)]
    pub tolerance_minus_mm: Option<f64>,
    #[serde(default)]
    pub tolerance_plus_mm: Option<f64>,
    pub source_text: String,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub measurement_id: Option<u64>,
    #[serde(default)]
    pub ocr_page: Option<u32>,
    #[serde(default)]
    pub ocr_bbox: Option<ReferenceOcrBox>,
    #[serde(default)]
    pub ocr_confidence: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReferenceOcrBox {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub image_width: u32,
    #[serde(default)]
    pub image_height: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct OcrTextLine {
    pub text: String,
    pub bbox: ReferenceOcrBox,
    pub confidence: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct RenderedPage {
    pub rgb: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Comparison {
    pub measured_mm: Option<f64>,
    pub expanded_uncertainty_mm: Option<f64>,
    pub lower_limit_mm: Option<f64>,
    pub upper_limit_mm: Option<f64>,
    pub status: ComparisonStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComparisonStatus {
    ToConfirm,
    NotEvaluated,
    NotAssociated,
    Unavailable,
    InTolerance,
    OutOfTolerance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartStatus {
    InTolerance,
    OutOfTolerance,
    Incomplete,
    NoDimensions,
}

impl PartStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::InTolerance => "Toutes les cotes comparées sont dans la tolérance",
            Self::OutOfTolerance => "Au moins une cote est hors tolérance",
            Self::Incomplete => "Comparaison incomplète",
            Self::NoDimensions => "Aucune cote à comparer",
        }
    }
}

impl ComparisonStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::ToConfirm => "À confirmer",
            Self::NotEvaluated => ConformityStatus::NotApplicable.label(),
            Self::NotAssociated => "Non associée",
            Self::Unavailable => "Mesure indisponible",
            Self::InTolerance => "Dans la tolérance",
            Self::OutOfTolerance => "Hors tolérance",
        }
    }
}

impl ReferenceDocument {
    pub fn new(path: &Path, extracted_text: String, dimensions: Vec<ReferenceDimension>) -> Self {
        Self {
            source_file: path.to_string_lossy().into_owned(),
            source_fingerprint: crate::dper_source::fingerprint_file(path).ok(),
            source_name: path.file_name().and_then(|name| name.to_str())
                .unwrap_or("document de référence").to_owned(),
            extracted_text,
            dimensions,
        }
    }
}

/// Lit le texte vectoriel des PDF et utilise Tesseract hors ligne pour les scans/images.
pub fn analyze_document(path: &Path) -> Result<ReferenceDocument, String> {
    let extension = extension(path)?;
    if !matches!(extension.as_str(), "pdf" | "png" | "jpg" | "jpeg" | "bmp" | "tif" | "tiff") {
        return Err("Formats acceptés : PDF, PNG, JPG, BMP et TIFF.".into());
    }
    if !path.is_file() {
        return Err(format!("Document introuvable : {}", path.display()));
    }

    let initial_fingerprint = crate::dper_source::fingerprint_file(path)?;
    let (text, dimensions) = if extension == "pdf" {
        let vector_text = extract_pdf_text(path).unwrap_or_default();
        let mut candidates = extract_pdf_text_dimensions(&vector_text);
        let vector_pages = candidates.iter().filter_map(|dimension| dimension.ocr_page)
            .collect::<Vec<_>>();
        let split_page_count = vector_text.split('\u{000C}').count();
        let page_count = split_page_count
            .saturating_sub(if vector_text.ends_with('\u{000C}') { 1 } else { 0 })
            .max(1);
        let has_pages_without_text_dimensions = candidates.len() < MAX_REFERENCE_DIMENSIONS
            && (1..=page_count.min(MAX_PDF_PAGES))
                .any(|page| !vector_pages.contains(&(page as u32)));
        if has_pages_without_text_dimensions {
            let pages = render_pdf_files(path, OCR_MAX_EDGE, MAX_PDF_PAGES)?;
            let mut recognized = if vector_pages.is_empty() { String::new() } else { vector_text };
            let mut ocr_dimension_index = 0usize;
            for (page_index, page_path) in pages.files.iter().enumerate() {
                let page_number = page_index as u32 + 1;
                if vector_pages.contains(&page_number) { continue; }
                let page = image_page(page_path, OCR_MAX_EDGE)?;
                let (page_text, lines) = ocr_page_with_lines(&page)?;
                if !recognized.is_empty() { recognized.push('\n'); }
                recognized.push_str(&format!("[Page {page_number} · OCR]\n"));
                recognized.push_str(&page_text);
                for line in lines {
                    for mut dimension in extract_dimensions(&line.text) {
                        if candidates.len() >= MAX_REFERENCE_DIMENSIONS { break; }
                        ocr_dimension_index += 1;
                        dimension.id = format!("ocr-{ocr_dimension_index}");
                        dimension.ocr_page = Some(page_number);
                        dimension.ocr_bbox = Some(line.bbox.clone());
                        dimension.ocr_confidence = line.confidence;
                        candidates.push(dimension);
                    }
                    if candidates.len() >= MAX_REFERENCE_DIMENSIONS { break; }
                }
                if candidates.len() >= MAX_REFERENCE_DIMENSIONS { break; }
            }
            (recognized, candidates)
        } else {
            (vector_text, candidates)
        }
    } else {
        let (text, lines) = ocr_drawing_image(path)?;
        let mut dimensions = Vec::new();
        for line in lines {
            let mut proposals = extract_dimensions(&line.text);
            if let Some(nominal_mm) = raster_nominal_mm(&line.text) {
                proposals.push(ReferenceDimension {
                    id: String::new(), label: format!("{} mm", nominal_mm.to_string().replace('.', ",")),
                    nominal_mm, tolerance_minus_mm: None, tolerance_plus_mm: None,
                    source_text: source_text(&line.text), confirmed: false, measurement_id: None,
                    ocr_page: None, ocr_bbox: None, ocr_confidence: None,
                });
            }
            for mut dimension in proposals {
                if dimensions.len() >= MAX_REFERENCE_DIMENSIONS { break; }
                dimension.id = format!("ocr-{}", dimensions.len() + 1);
                dimension.ocr_page = Some(1);
                dimension.ocr_bbox = Some(line.bbox.clone());
                dimension.ocr_confidence = line.confidence;
                dimensions.push(dimension);
            }
            if dimensions.len() >= MAX_REFERENCE_DIMENSIONS { break; }
        }
        (text, dimensions)
    };

    let document = ReferenceDocument::new(path, text, dimensions);
    if document.source_fingerprint.as_deref() != Some(initial_fingerprint.as_str()) {
        return Err("Le document de référence a changé pendant sa lecture.".into());
    }
    Ok(document)
}

/// Rend les pages du document pour les inclure visuellement au rapport.
pub fn render_document(path: &Path) -> Result<Vec<RenderedPage>, String> {
    let extension = extension(path)?;
    if extension == "pdf" {
        return render_pdf(path, REPORT_MAX_EDGE, MAX_PDF_PAGES);
    } else if matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "tif" | "tiff") {
        return image_page(path, REPORT_MAX_EDGE).map(|page| vec![page]);
    } else {
        return Err("Le format du document de référence n'est pas pris en charge.".into());
    }
}

pub fn resolve_source(source_file: &str, relative_to: &Path) -> PathBuf {
    let source = PathBuf::from(source_file);
    if source.is_absolute() { source } else { relative_to.join(source) }
}

impl ReferenceDimension {
    pub(crate) fn tolerance_bounds_mm(&self) -> Option<(f64, f64)> {
        self.tolerance_minus_mm.zip(self.tolerance_plus_mm)
            .map(|(minus, plus)| (self.nominal_mm - minus, self.nominal_mm + plus))
    }
}

pub fn compare_dimension(dimension: &ReferenceDimension, measurements: &[Measurement]) -> Comparison {
    let bounds = dimension.tolerance_bounds_mm();
    let mut comparison = Comparison {
        measured_mm: None,
        expanded_uncertainty_mm: None,
        lower_limit_mm: bounds.map(|(lower, _)| lower),
        upper_limit_mm: bounds.map(|(_, upper)| upper),
        status: ComparisonStatus::ToConfirm,
    };
    if crate::dper_drawing::source_requires_structure_review(&dimension.source_text) {
        return comparison;
    }
    if !dimension.confirmed && bounds.is_some() {
        return comparison;
    }
    let Some(measurement_id) = dimension.measurement_id else {
        comparison.status = ComparisonStatus::NotAssociated;
        return comparison;
    };
    let Some(measurement) = measurements.iter().find(|measurement| measurement.id == measurement_id) else {
        comparison.status = ComparisonStatus::Unavailable;
        return comparison;
    };
    if measurement.is_numeric_resize() {
        return comparison;
    }
    let Some(measured_mm) = measurement_mm(measurement) else {
        comparison.status = ComparisonStatus::Unavailable;
        return comparison;
    };
    comparison.measured_mm = Some(measured_mm);
    // This comparator cannot establish current vision evidence or its uncertainty.
    if !measurement.origin.eq_ignore_ascii_case("vision") {
        comparison.expanded_uncertainty_mm = measurement.expanded_uncertainty_mm
            .filter(|uncertainty| uncertainty.is_finite() && *uncertainty > 0.0);
    }
    comparison.status = match (bounds, comparison.expanded_uncertainty_mm) {
        (None, _) => ComparisonStatus::NotEvaluated,
        (Some((lower, upper)), Some(uncertainty)) => {
            let tolerance = Tolerance { nominal: Some(dimension.nominal_mm), lower, upper };
            match classify_interval(measured_mm, uncertainty, tolerance).0 {
                ConformityStatus::Conforming => ComparisonStatus::InTolerance,
                ConformityStatus::Nonconforming => ComparisonStatus::OutOfTolerance,
                ConformityStatus::Indeterminate => ComparisonStatus::ToConfirm,
                ConformityStatus::NotApplicable => ComparisonStatus::NotEvaluated,
            }
        }
        (Some(_), None) => ComparisonStatus::ToConfirm,
    };
    comparison
}

pub fn part_status(document: &ReferenceDocument, measurements: &[Measurement]) -> PartStatus {
    if document.dimensions.is_empty() { return PartStatus::NoDimensions; }
    let comparisons = document.dimensions.iter()
        .map(|dimension| compare_dimension(dimension, measurements)).collect::<Vec<_>>();
    if comparisons.iter().any(|comparison| comparison.status == ComparisonStatus::OutOfTolerance) {
        PartStatus::OutOfTolerance
    } else if comparisons.iter().all(|comparison| comparison.status == ComparisonStatus::InTolerance) {
        PartStatus::InTolerance
    } else {
        PartStatus::Incomplete
    }
}

pub fn measurement_mm(measurement: &Measurement) -> Option<f64> {
    if measurement.is_construction || measurement.dependency_stale || measurement.is_numeric_resize() { return None; }
    let points = geometry::metric_points(measurement)?;
    let pixels = match measurement.kind {
        Tool::Distance if points.len() >= 2 => points[0].dist(points[1]),
        Tool::Polyline if points.len() >= 2 => geometry::polyline_length(&points),
        Tool::Spline => geometry::spline_length(measurement, true)?,
        Tool::Circle if points.len() >= 2 => {
            let scale_x = measurement.mm_per_pixel_x.or(measurement.mm_per_pixel).unwrap_or(1.0);
            let scale_y = measurement.mm_per_pixel_y.or(measurement.mm_per_pixel).unwrap_or(1.0);
            if (scale_x - scale_y).abs() > scale_x.max(scale_y) * 1e-9 { return None; }
            points[0].dist(points[1]) * 2.0
        }
        Tool::PointLineDistance if points.len() >= 3 => geometry::point_line_distance(
            points[0], points[1], points[2],
        )?,
        Tool::ParallelDistance if points.len() >= 4 => geometry::parallel_line_distance(
            points[0], points[1], points[2], points[3],
        )?.0,
        Tool::CircleFit if points.len() >= 3 => geometry::fit_circle(&points)?.radius * 2.0,
        Tool::Arc if points.len() >= 3 => {
            let arc = geometry::arc_geometry(&points)?;
            arc.radius * arc.sweep_radians.abs()
        }
        // A rectangle has two separate sides; the dimension to compare must be specified explicitly.
        Tool::Angle | Tool::Rectangle | Tool::Polygon | Tool::Ellipse | Tool::Coordinate
            | Tool::ObjectCount => return None,
        _ => return None,
    };
    let value = pixels;
    (value.is_finite() && value > 0.0).then_some(value)
}

fn extension(path: &Path) -> Result<String, String> {
    path.extension().and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "Le document doit avoir une extension reconnue.".to_owned())
}

fn extract_pdf_text(path: &Path) -> Result<String, String> {
    let output = Command::new("pdftotext")
        .arg("-layout").arg(path).arg("-")
        .output()
        .map_err(|error| format!("Extraction PDF locale indisponible (pdftotext) : {error}"))?;
    if !output.status.success() {
        return Err("Le texte du PDF n'a pas pu être extrait.".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn raster_nominal_mm(line: &str) -> Option<f64> {
    let lower = line.trim().to_ascii_lowercase();
    let number = if let Some(prefix) = lower.strip_suffix(')') {
        let (number, unit) = prefix.rsplit_once('(')?;
        (unit.trim() == "mm").then_some(number)?
    } else {
        lower.strip_suffix("mm")?
    };
    let number = number.trim().replace(',', ".");
    if !number.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    number.parse::<f64>().ok().filter(|value| value.is_finite() && *value > 0.0)
}

pub(crate) fn ocr_drawing_image(path: &Path) -> Result<(String, Vec<OcrTextLine>), String> {
    let (_, mut lines) = ocr_image_with_lines(path)?;
    let Ok(source) = image::open(path) else { return Ok(ocr_text_and_lines(lines)); };
    let Ok(temp) = TemporaryDirectory::new() else { return Ok(ocr_text_and_lines(lines)); };
    let (width, height) = (source.width(), source.height());
    let scale = (2300.0 / f64::from(width.max(height))).min(4.0);
    let scaled_size = |size| ((f64::from(size) * scale).round() as u32).max(1);
    let expanded = image::imageops::resize(&source.into_luma8(), scaled_size(width), scaled_size(height),
        image::imageops::FilterType::CatmullRom);
    let (w, h) = expanded.dimensions();
    let scan_path = temp.path.join("drawing-ocr.png");
    for (turn, scan) in [expanded.clone(), image::imageops::rotate90(&expanded), image::imageops::rotate270(&expanded)]
        .into_iter().enumerate()
    {
        if scan.save(&scan_path).is_err() { continue; }
        let Ok((_, extra)) = ocr_image_with_lines(&scan_path) else { continue; };
        for mut line in extra {
            let Some(nominal) = raster_nominal_mm(&line.text) else { continue; };
            let b = &line.bbox;
            let right = b.left.saturating_add(b.width);
            let bottom = b.top.saturating_add(b.height);
            let (left, top, right, bottom) = match turn {
                1 => (b.top, h.saturating_sub(right), bottom, h.saturating_sub(b.left)),
                2 => (w.saturating_sub(bottom), b.left, w.saturating_sub(b.top), right),
                _ => (b.left, b.top, right, bottom),
            };
            let to_source = |pixel, native, scaled| f64::from(pixel) * f64::from(native) / f64::from(scaled);
            let left = to_source(left, width, w).floor() as u32;
            let top = to_source(top, height, h).floor() as u32;
            let right = (to_source(right, width, w).ceil() as u32).min(width);
            let bottom = (to_source(bottom, height, h).ceil() as u32).min(height);
            if right <= left || bottom <= top { continue; }
            let bbox = ReferenceOcrBox { left, top, width: right - left, height: bottom - top,
                image_width: width, image_height: height };
            if lines.iter().any(|existing| {
                raster_nominal_mm(&existing.text) == Some(nominal) && ocr_boxes_overlap(&existing.bbox, &bbox)
            }) { continue; }
            line.bbox = bbox;
            lines.push(line);
        }
    }
    Ok(ocr_text_and_lines(lines))
}

fn ocr_boxes_overlap(a: &ReferenceOcrBox, b: &ReferenceOcrBox) -> bool {
    a.left < b.left.saturating_add(b.width) && b.left < a.left.saturating_add(a.width)
        && a.top < b.top.saturating_add(b.height) && b.top < a.top.saturating_add(a.height)
}

fn ocr_text_and_lines(lines: Vec<OcrTextLine>) -> (String, Vec<OcrTextLine>) {
    let text = lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n");
    (text, lines)
}

pub(crate) fn show_raster_ocr_zone(ui: &mut egui::Ui, path: &Path, fingerprint: Option<&str>, bbox: &ReferenceOcrBox) {
    if bbox.image_width == 0 || bbox.image_height == 0 {
        ui.weak("Position de la cote indisponible sur le dessin d’origine.");
        return;
    }
    let id = egui::Id::new("reference-raster-ocr-preview");
    let key = egui::Id::new((path, fingerprint));
    let cached = ui.ctx().data(|data| data.get_temp::<(egui::Id, egui::TextureHandle)>(id));
    let texture = if let Some((_, texture)) = cached.filter(|(saved, _)| *saved == key) {
        texture
    } else {
        let page = crate::dper_source::fingerprint_file(path).ok()
            .filter(|actual| Some(actual.as_str()) == fingerprint)
            .and_then(|_| image_page(path, 900).ok());
        let Some(page) = page else {
            ui.weak("Plan source indisponible ou modifié. Réimportez le dessin pour revoir la cote.");
            return;
        };
        let image = egui::ColorImage::from_rgb([page.width as usize, page.height as usize], &page.rgb);
        let texture = ui.ctx().load_texture("reference-plan-ocr", image, egui::TextureOptions::LINEAR);
        ui.ctx().data_mut(|data| data.insert_temp(id, (key, texture.clone())));
        texture
    };
    let native_size = texture.size_vec2();
    let scale = (ui.available_width() / native_size.x).min(1.0);
    let preview = ui.add(egui::Image::new((texture.id(), native_size * scale)));
    let to_screen = |x: u32, y: u32| egui::pos2(
        preview.rect.left() + preview.rect.width() * (x as f32 / bbox.image_width as f32).min(1.0),
        preview.rect.top() + preview.rect.height() * (y as f32 / bbox.image_height as f32).min(1.0),
    );
    let zone = egui::Rect::from_min_max(to_screen(bbox.left, bbox.top),
        to_screen(bbox.left.saturating_add(bbox.width), bbox.top.saturating_add(bbox.height)));
    let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(preview.rect));
    painter.rect_filled(zone, 1.0, egui::Color32::from_rgba_unmultiplied(255, 199, 39, 65));
    painter.rect_stroke(zone, 1.0, egui::Stroke::new(1.5, egui::Color32::from_rgb(164, 92, 0)), egui::StrokeKind::Inside);
}

pub(crate) fn ocr_image_with_lines(path: &Path) -> Result<(String, Vec<OcrTextLine>), String> {
    let (image_width, image_height) = image::image_dimensions(path)
        .map_err(|error| format!("Dimensions de l'image OCR illisibles : {error}"))?;
    let output = Command::new("tesseract")
        .arg(path).arg("stdout").args(["-l", "fra+eng", "--psm", "11"])
        .arg("tsv")
        .output()
        .map_err(|error| format!("OCR local indisponible (Tesseract) : {error}"))?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        let reason = reason.trim();
        return Err(if reason.is_empty() {
            format!("Échec de l'OCR local ({}). Vérifiez que Tesseract prend en charge la sortie TSV.", output.status)
        } else {
            format!("Échec de l'OCR local : {reason}")
        });
    }
    let tsv = String::from_utf8_lossy(&output.stdout);
    if !tsv.starts_with("level\tpage_num\t") {
        return Err("Tesseract n’a pas fourni de sortie TSV exploitable.".into());
    }
    let mut grouped: BTreeMap<(u32, u32, u32, u32), (String, u32, u32, u32, u32, f64, u32)> = BTreeMap::new();
    for row in tsv.lines().skip(1) {
        let fields = row.split('\t').collect::<Vec<_>>();
        if fields.len() < 12 || fields[0] != "5" { continue; }
        let (Ok(page), Ok(block), Ok(paragraph), Ok(line), Ok(left), Ok(top), Ok(width), Ok(height)) = (
            fields[1].parse::<u32>(), fields[2].parse::<u32>(), fields[3].parse::<u32>(),
            fields[4].parse::<u32>(), fields[6].parse::<u32>(), fields[7].parse::<u32>(),
            fields[8].parse::<u32>(), fields[9].parse::<u32>(),
        ) else { continue; };
        let text = fields[11].trim();
        if text.is_empty() { continue; }
        let confidence = fields[10].parse::<f64>().ok().filter(|value| *value >= 0.0);
        let entry = grouped.entry((page, block, paragraph, line)).or_insert((
            String::new(), left, top, left.saturating_add(width), top.saturating_add(height), 0.0, 0,
        ));
        if !entry.0.is_empty() { entry.0.push(' '); }
        entry.0.push_str(text);
        entry.1 = entry.1.min(left);
        entry.2 = entry.2.min(top);
        entry.3 = entry.3.max(left.saturating_add(width));
        entry.4 = entry.4.max(top.saturating_add(height));
        if let Some(confidence) = confidence { entry.5 += confidence; entry.6 += 1; }
    }
    let lines = grouped.into_values().map(|(text, left, top, right, bottom, confidence, count)| OcrTextLine {
        text, bbox: ReferenceOcrBox {
            left, top, width: right.saturating_sub(left), height: bottom.saturating_sub(top),
            image_width, image_height,
        },
        confidence: (count > 0).then_some(confidence / count as f64),
    }).collect::<Vec<_>>();
    Ok(ocr_text_and_lines(lines))
}

fn render_pdf(path: &Path, max_edge: u32, max_pages: usize) -> Result<Vec<RenderedPage>, String> {
    let pages = render_pdf_files(path, max_edge, max_pages)?;
    pages.files.iter().map(|page| image_page(page, max_edge)).collect()
}

struct RenderedPdfPages {
    _temporary: TemporaryDirectory,
    files: Vec<PathBuf>,
}

fn render_pdf_files(path: &Path, max_edge: u32, max_pages: usize) -> Result<RenderedPdfPages, String> {
    render_pdf_range(path, max_edge, 1, max_pages)
}

pub(crate) fn ocr_pdf_page(path: &Path, page: u32) -> Result<Vec<OcrTextLine>, String> {
    let page = page as usize;
    if !(1..=MAX_PDF_PAGES).contains(&page) {
        return Err("Page hors du domaine de l’OCR local.".into());
    }
    let pages = render_pdf_range(path, OCR_MAX_EDGE, page, page)?;
    ocr_image_with_lines(&pages.files[0]).map(|(_, lines)| lines)
}

fn render_pdf_range(path: &Path, max_edge: u32, first: usize, last: usize) -> Result<RenderedPdfPages, String> {
    if !path.is_file() { return Err(format!("Document introuvable : {}", path.display())); }
    let temp = TemporaryDirectory::new()?;
    let prefix = temp.path.join("page");
    let output = Command::new("pdftoppm")
        .args(["-png", "-scale-to"])
        .arg(max_edge.to_string())
        .arg("-f").arg(first.to_string())
        .arg("-l").arg(last.to_string())
        .arg(path).arg(&prefix)
        .output()
        .map_err(|error| format!("Rendu PDF local indisponible (pdftoppm) : {error}"))?;
    if !output.status.success() {
        return Err(format!("Impossible de rendre les pages du PDF : {}",
            String::from_utf8_lossy(&output.stderr).trim()));
    }
    let mut pages = fs::read_dir(&temp.path).map_err(|error| error.to_string())?
        .filter_map(Result::ok).map(|entry| entry.path())
        .filter(|page| page.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("png")))
        .collect::<Vec<_>>();
    pages.sort_by_key(|page| {
        page.file_stem().and_then(|stem| stem.to_str())
            .and_then(|stem| stem.rsplit('-').next())
            .and_then(|suffix| suffix.parse::<usize>().ok()).unwrap_or(usize::MAX)
    });
    if pages.is_empty() { return Err("Aucune page n'a pu être rendue depuis le PDF.".into()); }
    Ok(RenderedPdfPages { _temporary: temp, files: pages })
}

fn image_page(path: &Path, max_edge: u32) -> Result<RenderedPage, String> {
    let image = image::open(path).map_err(|error| format!("Document image illisible ({}): {error}", path.display()))?;
    let image = image.thumbnail(max_edge, max_edge).to_rgb8();
    let (width, height) = image.dimensions();
    Ok(RenderedPage { rgb: image.into_raw(), width, height })
}

fn ocr_page_with_lines(page: &RenderedPage) -> Result<(String, Vec<OcrTextLine>), String> {
    let temp = TemporaryDirectory::new()?;
    let image_path = temp.path.join("page.png");
    image::save_buffer_with_format(&image_path, &page.rgb, page.width, page.height,
        image::ColorType::Rgb8, image::ImageFormat::Png)
        .map_err(|error| format!("Préparation de la page PDF pour OCR impossible : {error}"))?;
    ocr_image_with_lines(&image_path)
}

fn extract_dimensions(text: &str) -> Vec<ReferenceDimension> {
    let mut dimensions = Vec::new();
    for line in text.lines() {
        if dimensions.len() >= MAX_REFERENCE_DIMENSIONS { break; }
        let line = collapse_numeric_spaces(line);
        let limit_markers = explicit_limit_markers(&line);
        let signed_pairs = find_signed_pair_markers(&line);
        if !limit_markers.is_empty() && !line.contains('±') && !line.contains("+/-")
            && signed_pairs.is_empty() {
            if let Some((minimum, maximum)) = explicit_limit_bounds(&line, &limit_markers) {
                let nominal = minimum + (maximum - minimum) / 2.0;
                let tolerance_minus = nominal - minimum;
                let tolerance_plus = maximum - nominal;
                if !nominal.is_finite() || !tolerance_minus.is_finite() || !tolerance_plus.is_finite() {
                    continue;
                }
                let source_text = source_text(&line);
                let index = dimensions.len() + 1;
                dimensions.push(ReferenceDimension {
                    id: format!("ocr-{index}"),
                    label: format!("MIN {} / MAX {} mm", decimal_label(minimum), decimal_label(maximum)),
                    nominal_mm: nominal,
                    tolerance_minus_mm: Some(tolerance_minus),
                    tolerance_plus_mm: Some(tolerance_plus),
                    source_text,
                    confirmed: false,
                    measurement_id: None,
                    ocr_page: None,
                    ocr_bbox: None,
                    ocr_confidence: None,
                });
                // Preserve the explicit bounds in the label; the midpoint carries
                // their exact interval through the existing comparison model.
                continue;
            }
        }
        let mut markers = line.match_indices('±').map(|(index, marker)| (index, index + marker.len()))
            .collect::<Vec<_>>();
        markers.extend(line.match_indices("+/-").map(|(index, marker)| (index, index + marker.len())));
        markers.extend(signed_pairs.iter().map(|(index, _)| (*index, *index)));
        markers.sort_unstable();
        for (start, end) in markers {
            // The second sign closes the asymmetric pair; it is not another tolerance marker.
            if signed_pairs.iter().any(|(_, second_sign)| *second_sign == start) {
                continue;
            }
            let before = &line[..start];
            let after = &line[end..];
            let Some((nominal, token_start)) = last_number(before) else { continue; };
            let (tolerance_minus, tolerance_plus, label) = if let Some((minus, plus)) = signed_tolerances(after) {
                (minus, plus, format!("{} +{} / -{} mm", decimal_label(nominal), decimal_label(plus), decimal_label(minus)))
            } else {
                let Some(tolerance) = first_number(after).map(|(value, _)| value) else { continue; };
                (tolerance, tolerance, format!("{} ± {} mm", decimal_label(nominal), decimal_label(tolerance)))
            };
            let preceding = before[..token_start].trim_end().chars().last();
            // Ignore OCR readings such as "4 x 3,5 ± 0,1": the multiplication
            // indicates a repeated pattern, not one unambiguous scalar dimension.
            if matches!(preceding, Some('x' | 'X' | '×')) { continue; }
            if !nominal.is_finite() || nominal <= 0.0
                || !tolerance_minus.is_finite() || !tolerance_plus.is_finite()
                || tolerance_minus < 0.0 || tolerance_plus < 0.0
                || tolerance_minus >= nominal || tolerance_plus >= nominal {
                continue;
            }
            let source_text = source_text(&line);
            let index = dimensions.len() + 1;
            dimensions.push(ReferenceDimension {
                id: format!("ocr-{index}"),
                label,
                nominal_mm: nominal,
                tolerance_minus_mm: Some(tolerance_minus),
                tolerance_plus_mm: Some(tolerance_plus),
                source_text,
                confirmed: false,
                measurement_id: None,
                ocr_page: None,
                ocr_bbox: None,
                ocr_confidence: None,
            });
        }
    }
    dimensions
}

fn extract_pdf_text_dimensions(text: &str) -> Vec<ReferenceDimension> {
    let mut dimensions = Vec::new();
    for (page_index, page_text) in text.split('\u{000C}').enumerate() {
        for mut dimension in extract_dimensions(page_text) {
            if dimensions.len() >= MAX_REFERENCE_DIMENSIONS { return dimensions; }
            dimension.id = format!("pdf-text-{}", dimensions.len() + 1);
            dimension.ocr_page = Some(page_index.saturating_add(1).min(u32::MAX as usize) as u32);
            dimensions.push(dimension);
        }
    }
    dimensions
}

fn find_signed_pair_markers(line: &str) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let mut cursor = 0;
    while cursor < line.len() {
        let Some((relative_index, character)) = line[cursor..].char_indices()
            .find(|(_, character)| matches!(*character, '+' | '-' | '−')) else { break; };
        let index = cursor + relative_index;
        let preceding = line[..index].chars().rev().find(|value| !value.is_whitespace());
        if preceding == Some('±') || last_number(&line[..index]).is_none() {
            cursor = index + character.len_utf8();
            continue;
        }
        if let Some((_, _, second_sign, second_end)) = signed_tolerance_pair(&line[index..]) {
            pairs.push((index, index + second_sign));
            cursor = index + second_end;
        } else {
            cursor = index + character.len_utf8();
        }
    }
    pairs
}

fn signed_tolerances(text: &str) -> Option<(f64, f64)> {
    let (tolerance_minus, tolerance_plus, _, _) = signed_tolerance_pair(text)?;
    Some((tolerance_minus, tolerance_plus))
}

fn signed_tolerance_pair(text: &str) -> Option<(f64, f64, usize, usize)> {
    let tokens = number_tokens(text);
    if tokens.len() < 2 { return None; }
    let (first_value, first_start) = tokens[0];
    let (second_value, second_start) = tokens[1];
    let sign_before = |start: usize| text[..start].char_indices().rev()
        .find(|(_, value)| !value.is_whitespace());
    let (_, first_sign) = sign_before(first_start)?;
    let (second_sign_index, second_sign) = sign_before(second_start)?;
    if !matches!(first_sign, '+' | '-' | '−') || !matches!(second_sign, '+' | '-' | '−') {
        return None;
    }
    let first_end = number_token_end(text, first_start)?;
    let separators = text.get(first_end..second_sign_index)?;
    if !separators.chars().all(|character| {
        character.is_whitespace() || matches!(character, '/' | '|' | ';' | ':' | '(' | ')')
    }) {
        return None;
    }
    let second_end = number_token_end(text, second_start)?;
    if first_sign == second_sign { return None; }
    if first_value < 0.0 || second_value < 0.0 { return None; }
    match (first_sign, second_sign) {
        ('+', '-' | '−') => Some((second_value, first_value, second_sign_index, second_end)),
        ('-' | '−', '+') => Some((first_value, second_value, second_sign_index, second_end)),
        _ => None,
    }
}

fn explicit_limit_markers(line: &str) -> Vec<(bool, usize, usize)> {
    let upper = line.to_ascii_uppercase();
    let mut markers = Vec::new();
    for (words, is_minimum) in [
        (&["MINIMUM", "MINI", "MIN"][..], true),
        (&["MAXIMUM", "MAXI", "MAX"][..], false),
    ] {
        for &word in words {
            for (start, _) in upper.match_indices(word) {
                let end = start + word.len();
                let before_is_boundary = start == 0 || !upper.as_bytes()[start - 1].is_ascii_alphanumeric();
                let after_is_boundary = end == upper.len() || !upper.as_bytes()[end].is_ascii_alphanumeric();
                if before_is_boundary && after_is_boundary {
                    markers.push((is_minimum, start, end));
                }
            }
        }
    }
    markers.sort_by_key(|marker| marker.1);
    markers
}

fn explicit_limit_bounds(line: &str, markers: &[(bool, usize, usize)]) -> Option<(f64, f64)> {
    if markers.iter().filter(|marker| marker.0).count() != 1
        || markers.iter().filter(|marker| !marker.0).count() != 1 {
        return None;
    }
    let tokens = number_tokens(line);
    let nearest_value = |marker_start: usize, marker_end: usize| -> Option<f64> {
        let mut candidates = tokens.iter().filter_map(|(value, start)| {
            let end = number_token_end(line, *start)?;
            let gap = if end <= marker_start { marker_start - end }
                else if *start >= marker_end { *start - marker_end }
                else { 0 };
            (gap <= 12).then_some((gap, *start >= marker_end, *value))
        }).collect::<Vec<_>>();
        // In the common "MIN 9.9 MAX 10.1" notation, the value after MAX
        // is equally distant from the marker as the preceding value. Resolve
        // that boundary tie in favor of the value following the marker.
        candidates.sort_by_key(|(gap, follows_marker, _)| (*gap, !*follows_marker));
        let (gap, follows_marker, value) = *candidates.first()?;
        if candidates.get(1).is_some_and(|(next_gap, next_follows_marker, _)|
            *next_gap == gap && *next_follows_marker == follows_marker)
        {
            return None;
        }
        Some(value)
    };
    let minimum = markers.iter().find(|marker| marker.0)
        .and_then(|marker| nearest_value(marker.1, marker.2))?;
    let maximum = markers.iter().find(|marker| !marker.0)
        .and_then(|marker| nearest_value(marker.1, marker.2))?;
    (minimum.is_finite() && maximum.is_finite() && minimum > 0.0 && maximum > minimum)
        .then_some((minimum, maximum))
}

fn number_token_end(text: &str, start: usize) -> Option<usize> {
    let suffix = text.get(start..)?;
    suffix.char_indices().take_while(|(_, character)| {
        character.is_ascii_digit() || *character == ',' || *character == '.'
    }).last().map(|(index, character)| start + index + character.len_utf8())
}

fn source_text(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(220).collect()
}

fn collapse_numeric_spaces(line: &str) -> String {
    let chars = line.chars().collect::<Vec<_>>();
    let mut result = String::with_capacity(line.len());
    for (index, character) in chars.iter().copied().enumerate() {
        if character.is_whitespace() {
            let previous = index.checked_sub(1).and_then(|at| chars.get(at)).copied();
            let next = chars.get(index + 1).copied();
            if previous.is_some_and(|value| value.is_ascii_digit() || value == ',' || value == '.')
                && next.is_some_and(|value| value.is_ascii_digit() || value == ',' || value == '.') {
                continue;
            }
        }
        result.push(character);
    }
    result
}

fn number_tokens(text: &str) -> Vec<(f64, usize)> {
    let mut tokens = Vec::new();
    let mut start = None;
    let mut token = String::new();
    for (index, character) in text.char_indices() {
        if character.is_ascii_digit() || character == ',' || character == '.' {
            if start.is_none() { start = Some(index); }
            token.push(if character == ',' { '.' } else { character });
        } else if let Some(token_start) = start.take() {
            if token.chars().any(|value| value.is_ascii_digit()) {
                if let Ok(value) = token.parse::<f64>() { tokens.push((value, token_start)); }
            }
            token.clear();
        }
    }
    if let Some(token_start) = start {
        if token.chars().any(|value| value.is_ascii_digit()) {
            if let Ok(value) = token.parse::<f64>() { tokens.push((value, token_start)); }
        }
    }
    tokens
}

fn last_number(text: &str) -> Option<(f64, usize)> { number_tokens(text).into_iter().last() }
fn first_number(text: &str) -> Option<(f64, usize)> { number_tokens(text).into_iter().next() }

fn decimal_label(value: f64) -> String {
    let mut label = format!("{value:.4}");
    while label.contains('.') && label.ends_with('0') { label.pop(); }
    if label.ends_with('.') { label.pop(); }
    label.replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distance_measurement(value_mm: f64, uncertainty_mm: Option<f64>) -> Measurement {
        Measurement { drawing_variant: None,
            is_construction: false, source_measurement_ids: Vec::new(), dependency_stale: false,
            id: 7,
            kind: Tool::Distance,
            points: vec![
                geometry::Point { x: 0.0, y: 0.0 },
                geometry::Point { x: value_mm * 100.0, y: 0.0 },
            ],
            label: "Longueur".into(),
            label_position_native_px: None,
            capture_id: "capture-test".into(),
            calibration_id: Some("cal-test".into()),
            mm_per_pixel: Some(0.01),
            mm_per_pixel_x: None,
            mm_per_pixel_y: None,
            expanded_uncertainty_mm: uncertainty_mm,
            origin: "test".into(),
            method: None,
            protocol_id: None,
            protocol_version: None,
        }
    }

    fn dimension(confirmed: bool, measurement_id: Option<u64>) -> ReferenceDimension {
        ReferenceDimension {
            id: "cote-1".into(), label: "Longueur".into(), nominal_mm: 1.0,
            tolerance_minus_mm: Some(0.1), tolerance_plus_mm: Some(0.1), source_text: "1 ± 0,1".into(),
            confirmed, measurement_id, ocr_page: None, ocr_bbox: None, ocr_confidence: None,
        }
    }

    #[test]
    fn llt_met_005_01_manual_comparison_applies_the_same_interval_boundaries() {
        let mut reference = dimension(true, Some(7));
        reference.nominal_mm = 10.0;
        reference.tolerance_minus_mm = Some(1.0);
        reference.tolerance_plus_mm = Some(1.0);
        for (value, uncertainty, expected) in [
            (10.0, Some(0.5), ComparisonStatus::InTolerance),
            (10.5, Some(0.5), ComparisonStatus::InTolerance),
            (11.5, Some(0.5), ComparisonStatus::ToConfirm),
            (12.0, Some(0.5), ComparisonStatus::OutOfTolerance),
            (10.0, None, ComparisonStatus::ToConfirm),
        ] {
            let comparison = compare_dimension(&reference, &[distance_measurement(value, uncertainty)]);
            assert_eq!(comparison.status, expected, "m = {value}, U = {uncertainty:?}");
        }

        let measurement = distance_measurement(10.0, Some(0.5));
        reference.confirmed = false;
        assert_eq!(compare_dimension(&reference, std::slice::from_ref(&measurement)).status,
            ComparisonStatus::ToConfirm);

        reference.confirmed = true;
        reference.nominal_mm = f64::MAX;
        reference.tolerance_minus_mm = Some(f64::MAX);
        reference.tolerance_plus_mm = Some(f64::MAX);
        assert_eq!(compare_dimension(&reference, &[measurement]).status, ComparisonStatus::ToConfirm);
    }

    #[test]
    fn missing_limits_and_legacy_zero_tolerances_remain_distinct_after_reload() {
        let measurement = distance_measurement(1.0, Some(0.02));
        let mut saved = serde_json::to_value(dimension(true, Some(7))).unwrap();
        saved["tolerance_minus_mm"] = 0.0.into();
        saved["tolerance_plus_mm"] = 0.0.into();
        let exact: ReferenceDimension = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(exact.tolerance_bounds_mm(), Some((1.0, 1.0)));
        assert_eq!(compare_dimension(&exact, std::slice::from_ref(&measurement)).status, ComparisonStatus::ToConfirm);

        saved.as_object_mut().unwrap().remove("tolerance_minus_mm");
        saved.as_object_mut().unwrap().remove("tolerance_plus_mm");
        let missing: ReferenceDimension = serde_json::from_value(saved).unwrap();
        let missing: ReferenceDimension = serde_json::from_value(serde_json::to_value(missing).unwrap()).unwrap();
        let comparison = compare_dimension(&missing, &[measurement]);
        assert_eq!(comparison.measured_mm, Some(1.0));
        assert_eq!(comparison.lower_limit_mm, None);
        assert_eq!(comparison.upper_limit_mm, None);
        assert_eq!(comparison.status, ComparisonStatus::NotEvaluated);
    }

    #[test]
    fn llt_pln_001_01_reads_nominal_raster_dimensions_with_explicit_millimetres() {
        assert_eq!(raster_nominal_mm("43.18 (mm)"), Some(43.18));
        assert_eq!(raster_nominal_mm("21,082 ( mm )"), Some(21.082));
        assert_eq!(raster_nominal_mm("6.604 mm"), Some(6.604));
        for text in ["43.18", "43.18 cm", "43.18 (mm", "43.18 ± 0.1 mm", "LM2596 43.18 (mm)", "0 mm"] {
            assert_eq!(raster_nominal_mm(text), None, "{text}");
        }
    }

    #[test]
    fn extracts_symmetric_asymmetric_and_explicit_limit_dimensions() {
        let dimensions = extract_dimensions(
            "Ø 4,2 ± 0,1 mm\n4,2 +0,2/-0,1 mm\nMIN 9,9 MAX 10,1 mm",
        );

        assert_eq!(dimensions.len(), 3);
        assert!((dimensions[0].nominal_mm - 4.2).abs() < 1e-12);
        assert_eq!(dimensions[0].tolerance_minus_mm, Some(0.1));
        assert_eq!(dimensions[0].tolerance_plus_mm, Some(0.1));
        assert_eq!(dimensions[1].tolerance_minus_mm, Some(0.1));
        assert_eq!(dimensions[1].tolerance_plus_mm, Some(0.2));
        assert!((dimensions[2].nominal_mm - 10.0).abs() < 1e-12);
        assert!((dimensions[2].nominal_mm - dimensions[2].tolerance_minus_mm.unwrap() - 9.9).abs() < 1e-12);
        assert!((dimensions[2].nominal_mm + dimensions[2].tolerance_plus_mm.unwrap() - 10.1).abs() < 1e-12);
    }

    #[test]
    fn associates_pdf_text_dimensions_with_their_page() {
        let dimensions = extract_pdf_text_dimensions("4,2 ± 0,1 mm\u{000c}MIN 9,9 MAX 10,1 mm");

        assert_eq!(dimensions.len(), 2);
        assert_eq!(dimensions[0].ocr_page, Some(1));
        assert_eq!(dimensions[1].ocr_page, Some(2));
        assert_eq!(dimensions[0].id, "pdf-text-1");
    }

    #[test]
    fn numeric_resize_never_inherits_observed_values_or_conformity_after_reload_or_copy() {
        let original = distance_measurement(1.0, Some(0.02));
        assert_eq!(compare_dimension(&dimension(true, Some(7)), &[original.clone()]).status,
            ComparisonStatus::InTolerance);
        for (origin, method) in [
            ("numeric_resize", None),
            ("pattern", Some("Copie géométrique. [dper:numeric_resize:v1] Cote imposée")),
        ] {
            let mut imposed = original.clone();
            imposed.origin = origin.into();
            imposed.method = method.map(str::to_owned);
            let reloaded: Measurement = serde_json::from_str(&serde_json::to_string(&imposed).unwrap()).unwrap();
            assert!(reloaded.is_numeric_resize());
            assert!(geometry::result(&reloaded).starts_with("Géométrie imposée · "));
            assert_eq!(measurement_mm(&reloaded), None);
            let comparison = compare_dimension(&dimension(true, Some(7)), &[reloaded]);
            assert_eq!(comparison.status, ComparisonStatus::ToConfirm);
            assert_eq!(comparison.measured_mm, None);
            assert_eq!(comparison.expanded_uncertainty_mm, None);
        }
    }

    #[test]
    fn conformity_guard_band_requires_the_full_uncertainty_interval_inside_limits() {
        let inside = compare_dimension(&dimension(true, Some(7)), &[distance_measurement(1.0, Some(0.02))]);
        let overlapping_limit = compare_dimension(&dimension(true, Some(7)), &[distance_measurement(1.09, Some(0.02))]);
        let outside = compare_dimension(&dimension(true, Some(7)), &[distance_measurement(1.2, Some(0.02))]);
        let missing_uncertainty = compare_dimension(&dimension(true, Some(7)), &[distance_measurement(1.0, None)]);
        let unassociated = compare_dimension(&dimension(true, None), &[distance_measurement(1.0, Some(0.02))]);
        let unconfirmed = compare_dimension(&dimension(false, Some(7)), &[distance_measurement(1.0, Some(0.02))]);

        assert_eq!(inside.status, ComparisonStatus::InTolerance);
        assert_eq!(overlapping_limit.status, ComparisonStatus::ToConfirm);
        assert_eq!(outside.status, ComparisonStatus::OutOfTolerance);
        assert_eq!(missing_uncertainty.status, ComparisonStatus::ToConfirm);
        assert_eq!(unassociated.status, ComparisonStatus::NotAssociated);
        assert_eq!(unconfirmed.status, ComparisonStatus::ToConfirm);
    }

    #[test]
    fn global_status_never_calls_an_incomplete_document_conforming() {
        let document = ReferenceDocument {
            source_fingerprint: None,
            source_file: String::new(), source_name: "plan".into(), extracted_text: String::new(),
            dimensions: vec![dimension(true, Some(7)), dimension(true, None)],
        };

        assert_eq!(part_status(&document, &[distance_measurement(1.0, Some(0.02))]), PartStatus::Incomplete);
        assert_eq!(part_status(&ReferenceDocument { dimensions: Vec::new(), ..document }, &[]), PartStatus::NoDimensions);
    }

    #[test]
    fn vision_and_construction_do_not_inherit_manual_conformity() {
        let manual = distance_measurement(1.0, Some(0.02));
        assert_eq!(compare_dimension(&dimension(true, Some(7)), &[manual.clone()]).status,
            ComparisonStatus::InTolerance);
        let mut observed = manual.clone();
        observed.origin = "vision".into();
        let result = compare_dimension(&dimension(true, Some(7)), &[observed]);
        assert_eq!(result.status, ComparisonStatus::ToConfirm);
        assert_eq!(result.measured_mm, Some(1.0));
        let mut guide = manual;
        guide.is_construction = true;
        assert_eq!(compare_dimension(&dimension(true, Some(7)), &[guide]).status,
            ComparisonStatus::Unavailable);
    }

    #[test]
    fn stale_measurement_has_no_current_value_while_manual_root_remains_comparable() {
        let manual = distance_measurement(1.0, Some(0.02));
        assert_eq!(measurement_mm(&manual), Some(1.0));
        assert_eq!(compare_dimension(&dimension(true, Some(7)), &[manual.clone()]).status,
            ComparisonStatus::InTolerance);

        let mut stale = manual;
        stale.dependency_stale = true;
        assert_eq!(measurement_mm(&stale), None);
        let comparison = compare_dimension(&dimension(true, Some(7)), &[stale]);
        assert_eq!(comparison.measured_mm, None);
        assert_eq!(comparison.expanded_uncertainty_mm, None);
        assert_eq!(comparison.status, ComparisonStatus::Unavailable);
    }
}

struct TemporaryDirectory {
    path: PathBuf,
}

impl TemporaryDirectory {
    fn new() -> Result<Self, String> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let path = std::env::temp_dir().join(format!("dper-measure-reference-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).map_err(|error| format!("Dossier temporaire OCR inaccessible : {error}"))?;
        Ok(Self { path })
    }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.path); }


}
