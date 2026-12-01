//! Conservative drawing-to-control-plan interpretation. Drawing values are never calibration data.
//!
//! Text and geometry proposals retain their positions on the source drawing.
use crate::{
    dper_pdf_layout::{self, PdfBox, PdfLayout, PdfPageGeometry, PdfTextGroup},
    reference::{self, ReferenceDocument, ReferenceOcrBox},
};
use rmcp::schemars;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path, process::Command};

pub const DRAWING_SCHEMA_VERSION: u32 = 1;

const LINEAR_CALLOUT_LABELS: &[&str] = &[
    "longueur", "largeur", "hauteur", "épaisseur", "epaisseur", "distance",
    "entraxe", "length", "width", "height", "thickness",
];

#[path = "drawing_unit_context.rs"]
mod drawing_unit_context;
pub use drawing_unit_context::{DrawingUnitContext, DrawingUnitEvidence,
    DrawingUnitOrigin, DrawingUnitStatus};

#[path = "drawing_raster_shapes.rs"]
mod drawing_raster_shapes;
pub use drawing_raster_shapes::RasterShapeProposal;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DrawingControlPlan {
    pub schema_version: u32,
    pub source_name: String,
    pub source_file: Option<String>,
    /// Content binding established only by a stable, current file analysis.
    #[serde(default)]
    pub source_fingerprint: Option<String>,
    pub extraction_method: String,
    pub characteristics: Vec<DrawingCharacteristic>,
    pub warnings: Vec<String>,
    #[serde(default)]
    pub page_geometry: Vec<PdfPageGeometry>,
    #[serde(default)]
    pub spatial_text_groups: Vec<PdfTextGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raster_shapes: Vec<RasterShapeProposal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_context: Option<DrawingUnitContext>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DrawingCharacteristic {
    pub id: String,
    pub label: String,
    pub kind: DrawingDimensionKind,
    /// In `unit`, with no implicit millimetre conversion or assumed drawing scale.
    pub nominal: Option<f64>,
    pub unit: Option<DrawingUnit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_context: Option<DrawingUnitEvidence>,
    pub tolerance: Option<DrawingTolerance>,
    pub repetition: Option<u32>,
    pub source: DrawingSource,
    pub measurability: DrawingMeasurability,
    pub reasons: Vec<String>,
    /// Auditable interpretation proposals; source text and numeric values stay intact.
    #[serde(default)]
    pub interpretation_notes: Vec<String>,
    pub confirmed: bool,
    pub measurement_id: Option<u64>,
    /// Empty unless a later, evidence-backed interpretation supplies explicit relations.
    pub relations: Vec<DrawingRelation>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DrawingDimensionKind {
    Linear,
    Diameter,
    Radius,
    Angle,
    Depth,
    Thread,
    Geometric,
    Unknown,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DrawingUnit {
    Millimeter,
    Centimeter,
    Meter,
    Inch,
    Degree,
}

impl DrawingUnit {
    pub fn millimeters_per_unit(self) -> Option<f64> {
        match self {
            Self::Millimeter => Some(1.0),
            Self::Centimeter => Some(10.0),
            Self::Meter => Some(1000.0),
            Self::Inch => Some(25.4),
            Self::Degree => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DrawingTolerance {
    /// Absolute limits in the characteristic's unit, never an invented tolerance.
    pub lower_limit: f64,
    pub upper_limit: f64,
    pub kind: DrawingToleranceKind,
    pub source_text: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DrawingToleranceKind {
    Symmetric,
    Deviations,
    ExplicitLimits,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DrawingSource {
    /// The entire original text line, preserving spaces and symbols.
    pub exact_text: String,
    pub page: Option<u32>,
    pub bbox: Option<ReferenceOcrBox>,
    pub confidence: Option<f64>,
    pub method: String,
    /// UTF-8 byte offsets within exact_text, not image or PDF coordinates.
    pub text_start: Option<usize>,
    pub text_end: Option<usize>,
    /// PDF page points; this is independent from the optional OCR pixel box.
    #[serde(default)]
    pub pdf_bbox: Option<PdfBox>,
    #[serde(default)]
    pub word_ids: Vec<String>,
    /// Explicitly proposed reconstruction. `exact_text` and source words stay intact.
    #[serde(default)]
    pub interpretation_text: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DrawingMeasurability {
    PlanarCandidate,
    NeedsConfirmation,
    NotMeasurable2d,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DrawingRelation {
    pub kind: String,
    pub target_id: String,
    pub source_text: String,
}

impl DrawingCharacteristic {
    pub fn has_unresolved_unit_context(&self) -> bool {
        self.unit.is_none() || self.unit_context.as_ref().is_some_and(|context|
            !context.permits_unit(self.unit, self.confirmed))
    }

    pub fn nominal_mm(&self) -> Option<f64> {
        if self.has_unresolved_unit_context() { return None; }
        let value = self.nominal? * self.unit?.millimeters_per_unit()?;
        value.is_finite().then_some(value)
    }

    pub fn limits_mm(&self) -> Option<(f64, f64)> {
        if self.has_unresolved_unit_context() { return None; }
        let scale = self.unit?.millimeters_per_unit()?;
        let tolerance = self.tolerance.as_ref()?;
        let limits = (tolerance.lower_limit * scale, tolerance.upper_limit * scale);
        (limits.0.is_finite() && limits.1.is_finite()).then_some(limits)
    }
}

/// Historical scalar comparisons retain a source line but no structured plan.
pub(crate) fn source_requires_structure_review(text: &str) -> bool {
    text.lines().any(|line| parse_line(line, None, None).iter()
        .any(|feature| crate::drawing_structure::suspension_reason(feature).is_some()))
}

pub(crate) fn has_geometric_control_source(feature: &DrawingCharacteristic) -> bool {
    if feature.kind == DrawingDimensionKind::Geometric { return true; }
    let source = &feature.source;
    let text = source.interpretation_text.as_deref().unwrap_or(&source.exact_text);
    if !has_geometric_symbol(text) { return false; }
    parse_line(text, source.page, None).iter().any(|original|
        original.kind == DrawingDimensionKind::Geometric
            && source.text_start.is_none_or(|start| original.source.text_start == Some(start)))
}

pub(crate) fn declared_repetition(feature: &DrawingCharacteristic) -> Option<u32> {
    feature.repetition.or_else(|| {
        // Older plans dropped the repetition on the MIN/MAX parser path.
        let tolerance = feature.tolerance.as_ref()?;
        if tolerance.kind != DrawingToleranceKind::ExplicitLimits { return None; }
        let source = &feature.source;
        let text = source.interpretation_text.as_deref().unwrap_or(&source.exact_text);
        explicit_limits(text, source.page, None)?.repetition
    })
}

/// Propose an evidence-backed interpretation without confirming it or altering its source.
/// The supplied note identifies the drawing location or evidence justifying the proposal.
pub fn propose_interpretation(
    plan: &mut DrawingControlPlan,
    feature_id: &str,
    kind: DrawingDimensionKind,
    unit: Option<DrawingUnit>,
    source_note: &str,
) -> Result<(), String> {
    if source_note.trim().is_empty() || source_note.chars().count() > 2_000 {
        return Err(
            "La source de l'interprétation doit être renseignée et limitée à 2 000 caractères."
                .into(),
        );
    }
    if feature_id.trim().is_empty() {
        return Err("L'identifiant de caractéristique est obligatoire.".into());
    }
    let mut matching = plan
        .characteristics
        .iter()
        .enumerate()
        .filter(|(_, feature)| feature.id == feature_id);
    let index = matching
        .next()
        .map(|(index, _)| index)
        .ok_or("Caractéristique absente du plan de contrôle.")?;
    if matching.next().is_some() {
        return Err("Identifiant ambigu : plusieurs caractéristiques portent ce repère.".into());
    }
    let feature = &mut plan.characteristics[index];
    if let Some(context) = &mut feature.unit_context {
        if context.origin != DrawingUnitOrigin::Inline || feature.unit != unit {
            context.origin = DrawingUnitOrigin::InterpretationProposal;
        }
    }
    let note = format!(
        "Interprétation proposée : type {:?} -> {:?}; unité {:?} -> {:?}. Justification/source : {}",
        feature.kind, kind, feature.unit, unit, source_note,
    );
    let (measurability, reasons) =
        interpretation_assessment(kind, unit, feature.tolerance.is_some());
    feature.kind = kind;
    feature.unit = unit;
    feature.measurability = measurability;
    feature.reasons = reasons;
    feature.confirmed = false;
    feature.interpretation_notes.push(note);
    drawing_unit_context::append_context_reason(feature);
    Ok(())
}

/// Reuses the application's local PDF/image extraction, including its OCR provenance.
pub fn analyze_path(path: &Path) -> Result<DrawingControlPlan, String> {
    analyze_stable_path(path, analyze_source_path)
}

fn analyze_stable_path(
    path: &Path,
    analyze: impl FnOnce(&Path) -> Result<DrawingControlPlan, String>,
) -> Result<DrawingControlPlan, String> {
    let before = crate::dper_source::fingerprint_file(path)?;
    let mut plan = analyze(path)?;
    let after = crate::dper_source::fingerprint_file(path)?;
    if before != after {
        return Err("Le fichier source a changé pendant l'analyse ; reprenez le plan avant de poursuivre.".into());
    }
    plan.source_file = Some(path.to_string_lossy().into_owned());
    plan.source_fingerprint = Some(after);
    Ok(plan)
}

fn analyze_source_path(path: &Path) -> Result<DrawingControlPlan, String> {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("plan");
    let extension = path.extension().and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    if matches!(extension.as_deref(), Some("png" | "jpg" | "jpeg" | "bmp" | "tif" | "tiff")) {
        let image = image::open(path)
            .map_err(|error| format!("Image du plan illisible : {error}"))?
            .into_luma8();
        let (mut plan, lines) = match reference::ocr_drawing_image(path) {
            Ok((text, lines)) => (from_raster_ocr(name, &text, &lines), lines),
            Err(error) => {
                let mut plan = empty_text_plan(name, &drawing_unit_context::text_context(""));
                plan.extraction_method = "local_raster_shapes_conservative".into();
                plan.warnings.push(format!("OCR indisponible sur le plan image : {error}"));
                (plan, Vec::new())
            }
        };
        let (shapes, truncated) = drawing_raster_shapes::propose(&image, &lines);
        plan.raster_shapes = shapes;
        plan.warnings[0] = "Les formes du plan image sont des propositions de régions fermées à vérifier. Elles ne définissent ni vue, ni association de cote.".into();
        if !plan.raster_shapes.is_empty() && plan.extraction_method == "local_raster_ocr_conservative" {
            plan.extraction_method = "local_raster_ocr_and_shapes_conservative".into();
        }
        if truncated {
            plan.warnings.push("Plafond de propositions de formes atteint ; poursuivez la revue sur l’image.".into());
        }
        return Ok(plan);
    }

    let mut spatial_warning = None;
    if extension.as_deref() == Some("pdf") {
        match dper_pdf_layout::extract_pdf_layout(path) {
            Ok(layout) if !layout.pages.is_empty() => {
                let mut plan = from_pdf_layout(layout, name);
                append_vector_diameters(&mut plan, |page| {
                    crate::dper_pdf_geometry::extract_pdf_geometry(path, page)
                });
                append_scan_proposals(&mut plan, |page| reference::ocr_pdf_page(path, page));
                return Ok(plan);
            }
            Ok(_) => {}
            Err(error) => spatial_warning = Some(error),
        }
    }
    let mut plan = analyze_legacy_path(path)?;
    if let Some(warning) = spatial_warning {
        plan.warnings.push(format!(
            "Positions PDF indisponibles ; lecture conservatrice de secours : {warning}"
        ));
    }
    Ok(plan)
}

/// Interpret local text groups independently, retaining all original word evidence.
/// No nearest-neighbour association, view identification or CAD relation is inferred.
pub fn from_pdf_layout(layout: PdfLayout, source_name: &str) -> DrawingControlPlan {
    let mut plan = DrawingControlPlan {
        schema_version: DRAWING_SCHEMA_VERSION, source_name: source_name.into(), source_file: None,
        source_fingerprint: None,
        extraction_method: "local_pdf_bbox_layout_conservative".into(), characteristics: Vec::new(),
        warnings: vec!["Les groupes PDF sont des propositions textuelles localisées ; ni vues, ni relations CAD, ni contours photo ne sont reconstruits.".into(),
            "Une cote du plan ne constitue jamais un étalon de calibration ni un contour mesuré.".into()],
        page_geometry: layout.pages, spatial_text_groups: layout.groups, raster_shapes: Vec::new(),
        unit_context: None,
    };
    plan.warnings.extend(layout.warnings);
    let context = drawing_unit_context::layout_context(&plan.spatial_text_groups);
    plan.unit_context = Some(context.clone());
    for group in &plan.spatial_text_groups {
        let proposed = group.proposed_text.as_deref().unwrap_or(&group.source_text);
        let parsed = parse_text_plan_with_context(proposed, source_name, &context);
        let mut localized = separate_callouts(group, &parsed.characteristics)
            .map(Vec::into_iter);
        for (index, mut candidate) in parsed.characteristics.into_iter().enumerate() {
            candidate.id = format!("{}-candidate-{}", group.source_line_id, index + 1);
            candidate.source.exact_text = group.source_text.clone();
            candidate.source.page = Some(group.page);
            candidate.source.pdf_bbox = Some(group.bbox);
            candidate.source.word_ids = group.word_ids.clone();
            if let Some((bounds, word_ids)) = localized.as_mut().and_then(Iterator::next) {
                candidate.source.pdf_bbox = Some(bounds);
                candidate.source.word_ids = word_ids;
            }
            candidate.source.method = "pdf_bbox_layout".into();
            if proposed != group.source_text {
                candidate.source.interpretation_text = Some(proposed.into());
                candidate.source.text_start = None;
                candidate.source.text_end = None;
                candidate.interpretation_notes.push(format!("Reconstruction textuelle proposée depuis les mots {} : {:?} -> {:?}. Aucun nominal n'est confirmé.",
                    group.word_ids.join(", "), group.source_text, proposed));
            }
            if group.proposed_text.is_none() {
                candidate.nominal = None;
                candidate.tolerance = None;
                candidate.measurability = DrawingMeasurability::NeedsConfirmation;
            }
            candidate
                .reasons
                .extend(group.suspension_reasons.iter().cloned());
            candidate.confirmed = false;
            plan.characteristics.push(candidate);
        }
    }
    if plan.characteristics.is_empty() {
        plan.warnings.push("Aucune cote explicite interprétable dans le texte vectoriel ; les groupes spatiaux restent disponibles pour revue.".into());
    }
    plan
}

// Some CAD exports draw the diameter sign as a ring and slash in one SVG
// path, in the gap between two separate text blocks.
fn append_vector_diameters(
    plan: &mut DrawingControlPlan,
    mut extract: impl FnMut(u32) -> Result<crate::dper_pdf_geometry::SvgGeometryDocument, String>,
) {
    use crate::dper_pdf_layout::TextOrientation;
    let mut vectors = std::collections::BTreeMap::new();
    for group in &plan.spatial_text_groups {
        let [count, noun] = group.source_text.split_whitespace().collect::<Vec<_>>()[..] else { continue; };
        if group.orientation != TextOrientation::Horizontal
            || !matches!(noun.to_lowercase().as_str(), "lamages" | "counterbores")
        { continue; }
        let Ok(count) = count.parse::<u32>() else { continue; };
        if !(2..=crate::dper_binding::MAX_OCCURRENCES).contains(&count) { continue; }

        let bounds = group.bbox;
        let height = bounds.y_max - bounds.y_min;
        let baseline = (bounds.y_min + bounds.y_max) * 0.5;
        let mut matches = plan.spatial_text_groups.iter().filter_map(|number| {
            let gap = number.bbox.x_min - bounds.x_max;
            if number.page != group.page || number.words.len() != 1
                || !(height * 0.3..=height * 2.0).contains(&gap)
                || ((number.bbox.y_min + number.bbox.y_max) * 0.5 - baseline).abs() > height * 0.15
            { return None; }
            let nominal = number.source_text.trim().replace(',', ".").parse::<f64>().ok()?;
            (nominal.is_finite() && nominal > 0.0).then_some((number, nominal))
        });
        let Some((number, nominal)) = matches.next() else { continue; };
        if matches.next().is_some() { continue; }

        let Ok(geometry) = vectors.entry(group.page).or_insert_with(|| extract(group.page))
        else { continue; };
        let Some(symbol) = vector_diameter_symbol(geometry, bounds, number.bbox) else { continue; };
        let mut candidate = characteristic(
            &format!("{} {}", group.source_text, number.source_text), Some(group.page),
            0, 0, DrawingDimensionKind::Diameter, Some(nominal), None, None, Some(count),
        );
        candidate.label = format!("{} Ø{}", group.source_text, number.source_text);
        candidate.id = format!("{}-vector-diameter", group.source_line_id);
        candidate.source.method = "pdf_bbox_layout_vector_diameter".into();
        candidate.source.pdf_bbox = Some(bounds.union(number.bbox));
        candidate.source.word_ids = group.word_ids.iter().chain(&number.word_ids).cloned().collect();
        candidate.source.interpretation_text = Some(candidate.label.clone());
        candidate.source.text_start = None;
        candidate.source.text_end = None;
        candidate.interpretation_notes.push(format!(
            "Signe de diamètre vectoriel {} entre deux blocs PDF. Vérifier la cote et les occurrences sur le plan.",
            symbol.id,
        ));
        if let Some(context) = &plan.unit_context {
            drawing_unit_context::apply_context(&mut candidate, context);
        }
        plan.characteristics.push(candidate);
    }
}

fn vector_diameter_symbol(
    geometry: &crate::dper_pdf_geometry::SvgGeometryDocument,
    label: PdfBox,
    number: PdfBox,
) -> Option<&crate::dper_pdf_geometry::VectorPrimitive> {
    let height = label.y_max - label.y_min;
    let in_gap = |bounds: &PdfBox| {
        bounds.x_min >= label.x_max && bounds.x_max <= number.x_min
            && bounds.y_min >= label.y_min && bounds.y_max <= label.y_max
    };
    let mut rings = geometry.primitives.iter().filter(|ring| {
        let points = &ring.points;
        if points.len() < 20 || !in_gap(&ring.bbox) { return false; }
        let Some(fit) = crate::geometry::fit_circle(points) else { return false; };
        let radius = fit.radius;
        if !(height * 0.12..=height * 0.42).contains(&radius)
            || fit.max_radial_error > radius * 0.04
            || points[0].dist(points[points.len() - 1]) > radius * 0.3
        { return false; }
        geometry.primitives.iter().any(|slash| {
            let [a, b] = slash.points.as_slice() else { return false; };
            if slash.source.element_index != ring.source.element_index || !in_gap(&slash.bbox) {
                return false;
            }
            let length = a.dist(*b);
            let center = crate::geometry::Point { x: (a.x + b.x) * 0.5, y: (a.y + b.y) * 0.5 };
            (radius * 2.05..=radius * 3.3).contains(&length)
                && center.dist(fit.center) <= radius * 0.18
                && (a.x - b.x).abs() >= length * 0.12 && (a.y - b.y).abs() >= length * 0.35
        })
    });
    let ring = rings.next()?;
    rings.next().is_none().then_some(ring)
}

const MAX_OCR_PROPOSALS: usize = 1_000;

fn localize_ocr_proposals(
    lines: &[reference::OcrTextLine],
    source_name: &str,
    context: &DrawingUnitContext,
    page: u32,
    method: &str,
    limit: usize,
) -> Vec<DrawingCharacteristic> {
    let mut proposals = Vec::new();
    let mut seen = BTreeSet::new();
    let id_prefix = if method == "pdf_page_ocr" { "pdf-ocr" } else { method };
    for (line_index, line) in lines.iter().enumerate() {
        let bounds = &line.bbox;
        if !seen.insert((normalized_line(&line.text), bounds.left, bounds.top, bounds.width,
            bounds.height, bounds.image_width, bounds.image_height))
        {
            continue;
        }
        let interpretation = (method == "ocr")
            .then(|| reference::raster_nominal_mm(&line.text)).flatten()
            .map(|nominal| format!("{nominal} mm"));
        let parsed = parse_text_plan_with_context(interpretation.as_deref().unwrap_or(&line.text), source_name, context);
        for (candidate_index, mut candidate) in parsed.characteristics.into_iter()
            .take(limit - proposals.len()).enumerate()
        {
            if let Some(interpretation) = interpretation.as_ref().filter(|text| *text != &line.text) {
                candidate.source.exact_text = line.text.clone();
                candidate.source.interpretation_text = Some(interpretation.clone());
                candidate.source.text_start = None;
                candidate.source.text_end = None;
            }
            candidate.id = format!("{id_prefix}-p{page}-line-{}-candidate-{}", line_index + 1, candidate_index + 1);
            candidate.source.page = Some(page);
            candidate.source.bbox = Some(bounds.clone());
            candidate.source.confidence = line.confidence;
            candidate.source.method = method.into();
            candidate.reasons.push("Relire la cote OCR à sa position sur le plan avant de confirmer l’interprétation.".into());
            proposals.push(candidate);
        }
        if proposals.len() == limit {
            break;
        }
    }
    proposals
}

fn from_raster_ocr(
    name: &str,
    text: &str,
    lines: &[reference::OcrTextLine],
) -> DrawingControlPlan {
    let context = drawing_unit_context::text_context(text);
    let mut plan = empty_text_plan(name, &context);
    plan.extraction_method = "local_raster_ocr_conservative".into();
    plan.characteristics = localize_ocr_proposals(lines, name, &context, 1, "ocr", MAX_OCR_PROPOSALS);
    if plan.characteristics.is_empty() {
        plan.warnings.push("Aucune cote explicite reconnue par OCR ; relisez l’image du plan.".into());
    } else {
        plan.warnings.push(format!("{} proposition(s) OCR à vérifier sur l’image du plan.", plan.characteristics.len()));
    }
    if plan.characteristics.len() == MAX_OCR_PROPOSALS {
        plan.warnings.push("Plafond de 1 000 propositions OCR atteint ; des cotes peuvent rester à relever sur l’image.".into());
    }
    plan
}

fn append_scan_proposals(
    plan: &mut DrawingControlPlan,
    mut recognize: impl FnMut(u32) -> Result<Vec<reference::OcrTextLine>, String>,
) {
    let mut remaining = MAX_OCR_PROPOSALS;
    // A scanned sheet may use different units. Only inline OCR units are
    // proposed; the vector cartouche must not supply a scanned dimension's unit.
    let inline_only = drawing_unit_context::text_context("");
    for page in plan.page_geometry.iter().map(|geometry| geometry.page) {
        if plan.spatial_text_groups.iter().any(|group| group.page == page) {
            continue;
        }
        if remaining == 0 {
            plan.warnings.push(format!("Page {page} : plafond des propositions OCR atteint ; poursuivez la revue sur le PDF."));
            continue;
        }
        let lines = match recognize(page) {
            Ok(lines) => lines,
            Err(error) => {
                plan.warnings.push(format!("Page {page} sans texte vectoriel localisable ; OCR indisponible : {error}"));
                continue;
            }
        };
        let proposals = localize_ocr_proposals(&lines, &plan.source_name, &inline_only, page, "pdf_page_ocr", remaining);
        let added = proposals.len();
        remaining -= added;
        plan.characteristics.extend(proposals);
        if added == 0 {
            plan.warnings.push(format!("Page {page} sans texte vectoriel localisable : aucune cote explicite reconnue par OCR ; relisez le PDF."));
        } else {
            plan.extraction_method = "local_pdf_bbox_layout_and_page_ocr_conservative".into();
            plan.warnings.push(format!("Page {page} : {added} proposition(s) OCR à vérifier sur le PDF."));
            if remaining == 0 {
                plan.warnings.push("Plafond de 1 000 propositions OCR atteint ; des cotes peuvent rester à relever sur le PDF.".into());
            }
        }
    }
}

/// Refine a shared line only when every supported callout maps back to disjoint
/// PDF words in the original order. Poppler supplies boxes for whole words.
fn separate_callouts(
    group: &PdfTextGroup,
    candidates: &[DrawingCharacteristic],
) -> Option<Vec<(PdfBox, Vec<String>)>> {
    use crate::dper_pdf_layout::TextOrientation;
    if candidates.len() < 2 || group.proposed_text.as_deref() != Some(group.source_text.as_str())
        || group.orientation == TextOrientation::Ambiguous
    {
        return None;
    }
    let mut next_start = 0;
    let mut words = Vec::new();
    for word in &group.words {
        let start = next_start;
        let end = start + word.text.len();
        if group.source_text.get(start..end) != Some(word.text.as_str()) {
            return None;
        }
        words.push((start, end, word));
        next_start = end + 1;
    }
    if next_start != group.source_text.len() + 1 {
        return None;
    }
    let mut used = std::collections::BTreeSet::new();
    candidates.iter().map(|candidate| {
        let source = &candidate.source;
        if source.exact_text != group.source_text {
            return None;
        }
        let start = source.text_start?;
        let end = source.text_end?;
        let (_, unit_end) = following_unit(group.source_text.get(end..)?);
        let first = words.iter().position(|&(lo, hi, _)| lo <= start && start < hi)?;
        use DrawingDimensionKind::{Angle, Diameter, Linear, Radius};
        let needs_marker = matches!(candidate.kind, Diameter | Radius);
        if !needs_marker {
            let inline_unit = candidate.unit.filter(|_| candidate.unit_context.as_ref()
                .is_some_and(|evidence| evidence.origin == DrawingUnitOrigin::Inline));
            let compatible = match (candidate.kind, inline_unit) {
                (Linear, Some(unit)) => unit.millimeters_per_unit().is_some(),
                (Angle, Some(DrawingUnit::Degree)) => true,
                _ => false,
            };
            if !compatible || candidate.nominal.is_none() {
                return None;
            }
        }
        let marker_word = |text: &str| match candidate.kind {
            Diameter => matches!(text, "ø" | "⌀" | "φ" | "diamètre" | "diametre" | "diameter"),
            Radius => matches!(text, "r" | "rayon" | "radius"),
            Linear => LINEAR_CALLOUT_LABELS.contains(&text),
            Angle => text == "angle",
            _ => false,
        };
        let (word_start, _, _) = words[first];
        let inline_marker = group.source_text.get(word_start..start)?;
        let first = if inline_marker.is_empty() {
            match first.checked_sub(1).filter(|&index| marker_word(&words[index].2.text.to_lowercase())) {
                Some(previous) => previous,
                None if !needs_marker => first,
                None => return None,
            }
        } else if marker_word(&inline_marker.to_lowercase()) {
            first
        } else {
            return None;
        };
        let selected = words[first..].iter().take_while(|(lo, _, _)| *lo < end + unit_end)
            .map(|(_, _, word)| *word).collect::<Vec<_>>();
        if selected.is_empty()
            || selected.windows(2).any(|pair|
                !dper_pdf_layout::adjacent(pair[0], pair[1], group.orientation))
            || selected.iter().any(|word| !used.insert(word.id.as_str()))
        {
            return None;
        }
        let bounds = selected.iter().map(|word| word.bbox)
            .reduce(PdfBox::union)?;
        Some((bounds, selected.into_iter().map(|word| word.id.clone()).collect()))
    }).collect()
}

fn analyze_legacy_path(path: &Path) -> Result<DrawingControlPlan, String> {
    match reference::analyze_document(path) {
        Ok(document) => Ok(from_reference_document(&document)),
        Err(extraction_error) => {
            // Existing extraction falls back to OCR when no toleranced dimension is
            // recognized. A vector PDF with plain dimensions remains usable if OCR
            // is unavailable, without silently losing that original failure.
            if !path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
                || !path.is_file()
            {
                return Err(extraction_error);
            }
            let output = Command::new("pdftotext")
                .arg("-layout")
                .arg(path)
                .arg("-")
                .output();
            let Ok(output) = output else {
                return Err(extraction_error);
            };
            let text = String::from_utf8_lossy(&output.stdout);
            if !output.status.success() || text.trim().is_empty() {
                return Err(extraction_error);
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("plan PDF");
            let mut plan = parse_text_plan(&text, name);
            plan.source_file = Some(path.to_string_lossy().into_owned());
            plan.extraction_method = "local_pdf_text_without_ocr".into();
            plan.warnings.push(format!(
                "Extraction de référence incomplète ; texte PDF conservé : {extraction_error}"
            ));
            Ok(plan)
        }
    }
}

/// Builds a plan from raw text and augments candidates with existing extraction evidence.
/// Legacy `_mm` fields alone are deliberately not evidence of a drawing's unit.
pub fn from_reference_document(document: &ReferenceDocument) -> DrawingControlPlan {
    let mut plan = parse_text_plan(&document.extracted_text, &document.source_name);
    let context = plan.unit_context.clone().unwrap();
    plan.source_file = (!document.source_file.is_empty()).then(|| document.source_file.clone());
    plan.extraction_method = "local_pdf_text_or_ocr_conservative".into();
    let mut associated = BTreeSet::new();
    for dimension in &document.dimensions {
        let normalized = normalized_line(&dimension.source_text);
        let matched = plan
            .characteristics
            .iter_mut()
            .enumerate()
            .find(|(index, candidate)| {
                let line = normalized_line(&candidate.source.exact_text);
                let same_source =
                    !normalized.is_empty() && (line == normalized || line.starts_with(&normalized));
                let same_page =
                    dimension.ocr_page.is_none() || candidate.source.page == dimension.ocr_page;
                !associated.contains(index)
                    && same_source
                    && same_page
                    && candidate_matches_reference(candidate, dimension)
            });
        if let Some((index, candidate)) = matched {
            associated.insert(index);
            candidate.id = dimension.id.clone();
            candidate.source.bbox = dimension.ocr_bbox.clone();
            candidate.source.confidence = dimension.ocr_confidence;
            candidate.source.method = if dimension.ocr_bbox.is_some() {
                "ocr"
            } else {
                "pdf_text"
            }
            .into();
            candidate.measurement_id = dimension.measurement_id;
            candidate.confirmed = dimension.confirmed;
            continue;
        }
        let extracted = parse_text_plan_with_context(&dimension.source_text, &document.source_name, &context);
        let mut candidate = extracted
            .characteristics
            .into_iter()
            .find(|candidate| candidate_matches_reference(candidate, dimension))
            .unwrap_or_else(|| {
                characteristic(
                    &dimension.source_text,
                    dimension.ocr_page,
                    0,
                    dimension.source_text.len(),
                    DrawingDimensionKind::Unknown,
                    Some(dimension.nominal_mm),
                    None,
                    None,
                    None,
                )
            });
        if candidate.unit_context.is_none() {
            drawing_unit_context::apply_context(&mut candidate, &context);
        }
        candidate.id = dimension.id.clone();
        candidate.source.page = dimension.ocr_page;
        candidate.source.bbox = dimension.ocr_bbox.clone();
        candidate.source.confidence = dimension.ocr_confidence;
        candidate.source.method = "legacy_reference_text".into();
        candidate.confirmed = dimension.confirmed;
        candidate.measurement_id = dimension.measurement_id;
        associated.insert(plan.characteristics.len());
        plan.characteristics.push(candidate);
    }
    plan
}

fn candidate_matches_reference(
    candidate: &DrawingCharacteristic,
    dimension: &reference::ReferenceDimension,
) -> bool {
    // Existing ReferenceDimension only stores millimetres. Match its numeric text values
    // without treating that storage convention as a physical unit declaration.
    candidate
        .nominal
        .is_some_and(|value| close(value, dimension.nominal_mm))
        || candidate.tolerance.as_ref().zip(dimension.tolerance_bounds_mm())
            .is_some_and(|(tolerance, (lower, upper))| {
                close(tolerance.lower_limit, lower) && close(tolerance.upper_limit, upper)
            })
}

fn close(a: f64, b: f64) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= a.abs().max(b.abs()).max(1.0) * 1e-10
}

fn normalized_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Reads explicit dimension text only. Unsupported notation stays unconfirmed;
/// no implicit relation, drawing scale, general tolerance table or unit is invented.
pub fn parse_text_plan(text: &str, source_name: &str) -> DrawingControlPlan {
    let context = drawing_unit_context::text_context(text);
    parse_text_plan_with_context(text, source_name, &context)
}

fn empty_text_plan(source_name: &str, context: &DrawingUnitContext) -> DrawingControlPlan {
    DrawingControlPlan {
        schema_version: DRAWING_SCHEMA_VERSION,
        source_name: source_name.into(),
        source_file: None,
        source_fingerprint: None,
        extraction_method: "conservative_explicit_text".into(),
        characteristics: Vec::new(),
        page_geometry: Vec::new(),
        spatial_text_groups: Vec::new(),
        raster_shapes: Vec::new(),
        unit_context: Some(context.clone()),
        warnings: vec![
            "Lecture conservative du texte : vues, contours, références et relations géométriques non reconstruits.".into(),
            "Une cote du plan ne constitue jamais un étalon de calibration ni un contour mesuré.".into(),
        ],
    }
}

fn parse_text_plan_with_context(text: &str, source_name: &str, context: &DrawingUnitContext) -> DrawingControlPlan {
    let mut plan = empty_text_plan(source_name, context);
    let mut page = 1u32;
    for page_text in text.split('\u{000c}') {
        for line in page_text.lines() {
            if let Some(ocr_page) = ocr_page_marker(line) {
                page = ocr_page;
                continue;
            }
            let lower = line.to_lowercase();
            if lower.contains("iso 2768")
                || lower.contains("tolérances générales")
                || lower.contains("tolerances generales")
                || lower.contains("general tolerances")
            {
                plan.warnings.push(format!(
                    "Tolérance générale à interpréter explicitement : {line}"
                ));
                continue;
            }
            if metadata_line(&lower) {
                continue;
            }
            let mut candidates = parse_line(line, Some(page), None);
            for candidate in &mut candidates {
                drawing_unit_context::apply_context(candidate, context);
                candidate.id = format!("drawing-{}", plan.characteristics.len() + 1);
                plan.characteristics.push(candidate.clone());
            }
        }
        page = page.saturating_add(1);
    }
    if plan.characteristics.is_empty() {
        plan.warnings.push("Aucune cote textuelle explicite reconnue ; une lecture visuelle du plan reste nécessaire.".into());
    }
    plan
}

fn ocr_page_marker(line: &str) -> Option<u32> {
    let trimmed = line.trim();
    if !trimmed.starts_with("[Page ") || !trimmed.ends_with(']') {
        return None;
    }
    trimmed[6..trimmed.len() - 1].split_whitespace().next()?.parse().ok()
}

fn metadata_line(lower: &str) -> bool {
    [
        "échelle",
        "echelle",
        "scale",
        "page ",
        "sheet ",
        "feuille ",
        "révision",
        "revision",
        "date ",
        "dessin ",
        "drawing no",
        "format ",
        "masse",
        "mass ",
        "poids",
        "weight ",
        "unités",
        "unites",
        "units",
    ]
    .iter()
    .any(|prefix| lower.trim_start().starts_with(prefix))
}

fn unit_word(word: &str) -> Option<DrawingUnit> {
    match word {
        "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" | "millimètre"
        | "millimètres" => Some(DrawingUnit::Millimeter),
        "cm" => Some(DrawingUnit::Centimeter),
        "m" => Some(DrawingUnit::Meter),
        "in" | "inch" | "inches" | "pouce" | "pouces" => Some(DrawingUnit::Inch),
        "deg" | "degree" | "degrees" | "degré" | "degrés" => Some(DrawingUnit::Degree),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug)]
struct Number {
    value: f64,
    start: usize,
    end: usize,
}

fn numbers(text: &str) -> Vec<Number> {
    let mut result = Vec::new();
    let mut cursor = 0;
    while cursor < text.len() {
        let character = text[cursor..].chars().next().unwrap();
        if !character.is_ascii_digit() {
            cursor += character.len_utf8();
            continue;
        }
        let start = cursor;
        while cursor < text.len() {
            let character = text[cursor..].chars().next().unwrap();
            if !character.is_ascii_digit() && character != '.' && character != ',' {
                break;
            }
            cursor += character.len_utf8();
        }
        if let Ok(value) = text[start..cursor].replace(',', ".").parse::<f64>() {
            if value.is_finite() {
                result.push(Number {
                    value,
                    start,
                    end: cursor,
                });
            }
        }
    }
    result
}

fn following_unit(text: &str) -> (Option<DrawingUnit>, usize) {
    let leading = text.len() - text.trim_start().len();
    let trimmed = text.trim_start();
    if trimmed.starts_with('°') {
        return (Some(DrawingUnit::Degree), leading + '°'.len_utf8());
    }
    if trimmed.starts_with('"') || trimmed.starts_with('″') {
        return (
            Some(DrawingUnit::Inch),
            leading + trimmed.chars().next().unwrap().len_utf8(),
        );
    }
    let end = trimmed
        .char_indices()
        .take_while(|(_, c)| c.is_alphabetic())
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    // Uppercase M is a datum/revision/thread symbol, never the SI metre symbol m.
    let unit = if &trimmed[..end] == "M" {
        None
    } else {
        unit_word(&trimmed[..end].to_lowercase())
    };
    (unit, if unit.is_some() { leading + end } else { 0 })
}

fn parse_line(
    line: &str,
    page: Option<u32>,
    declared: Option<DrawingUnit>,
) -> Vec<DrawingCharacteristic> {
    let tokens = numbers(line);
    if tokens.is_empty() {
        return Vec::new();
    }
    let lower_line = line.to_lowercase();
    let prose_count = (lower_line.contains("depth") || lower_line.contains("profondeur"))
        && [" of ", " des ", " the "]
            .iter()
            .any(|word| lower_line.contains(word))
        && !line.contains('±')
        && !line.contains("+/-")
        && !tokens
            .iter()
            .any(|token| following_unit(&line[token.end..]).0.is_some());
    if prose_count {
        return Vec::new();
    }
    if tokens.windows(2).any(|pair| {
        line[pair[0].end..pair[1].start]
            .chars()
            .all(char::is_whitespace)
    }) && (line.contains('±')
        || line.contains("+/-")
        || tokens
            .iter()
            .any(|token| following_unit(&line[token.end..]).0.is_some()))
    {
        let mut candidate = characteristic(
            line,
            page,
            0,
            line.len(),
            DrawingDimensionKind::Unknown,
            None,
            None,
            None,
            None,
        );
        candidate.reasons.push("Chiffres fragmentés sans preuve spatiale : aucun nominal n'est choisi dans cette ligne.".into());
        return vec![candidate];
    }
    if let Some(candidate) = explicit_limits(line, page, declared) {
        return vec![candidate];
    }
    if line
        .split_whitespace()
        .any(|word| word.trim_matches([':', '=']).eq_ignore_ascii_case("MIN"))
        && line
            .split_whitespace()
            .any(|word| word.trim_matches([':', '=']).eq_ignore_ascii_case("MAX"))
    {
        let mut candidate = characteristic(
            line,
            page,
            0,
            line.len(),
            DrawingDimensionKind::Unknown,
            None,
            None,
            None,
            None,
        );
        candidate
            .reasons
            .push("Limites MIN/MAX illisibles ou inversées ; aucun intervalle exploitable.".into());
        return vec![candidate];
    }
    let mut result = Vec::new();
    let mut index = 0;
    let mut pending_repetition = None;
    let mut context_start = 0;
    while index < tokens.len() {
        let token = tokens[index];
        let before = &line[context_start..token.start];
        let after = &line[token.end..];
        let lower_before = before.to_lowercase();
        let after_trimmed = after.trim_start();
        let multiplicative = after_trimmed.starts_with(['x', 'X', '×']);
        let repeated_named = after_trimmed.to_lowercase().starts_with("trous ")
            || after_trimmed.to_lowercase().starts_with("holes ");
        if token.value >= 1.0
            && token.value.fract() == 0.0
            && token.value <= u32::MAX as f64
            && (multiplicative || repeated_named)
            && index + 1 < tokens.len()
            && !ends_symbol(before, "M")
        {
            let following = if multiplicative {
                after_trimmed[after_trimmed.chars().next().unwrap().len_utf8()..].trim_start()
            } else {
                after_trimmed
            };
            if multiplicative && !following.starts_with(['Ø', 'ø', '⌀', 'φ', 'R', 'M']) {
                let mut ambiguous = characteristic(
                    line,
                    page,
                    token.start,
                    line.len(),
                    DrawingDimensionKind::Unknown,
                    None,
                    None,
                    None,
                    None,
                );
                ambiguous.reasons.push("Notation multiplicative ambiguë : répétition et dimensions de rectangle non distinguées.".into());
                result.push(ambiguous);
                break;
            }
            pending_repetition = Some(token.value as u32);
            context_start = token.end;
            index += 1;
            continue;
        }
        let (direct_unit, unit_end) = following_unit(after);
        let mut kind = classify_kind(before, direct_unit);
        if after.chars().next().is_some_and(|c| c.is_alphanumeric())
            && direct_unit.is_none()
            && kind != DrawingDimensionKind::Thread
        {
            // R2C1, part designations and numeric exponents are not a radius R2.
            index += 1;
            continue;
        }
        let embedded = before.chars().last().is_some_and(|c| c.is_alphanumeric());
        let identifier_decimal = before.ends_with('.')
            && before[..before.len() - 1]
                .chars()
                .last()
                .is_some_and(|c| c.is_alphanumeric());
        if (kind == DrawingDimensionKind::Unknown && embedded) || identifier_decimal {
            // Part numbers, datum identifiers and scientific notation are not dimensions.
            index += 1;
            continue;
        }
        let (mut tolerance, tolerance_end) = parse_tolerance(line, token, token.end + unit_end);
        let tolerance_rest = &line[token.end + unit_end..];
        let tolerance_trimmed = tolerance_rest.trim_start();
        let explicit_tolerance_marker = tolerance_trimmed.starts_with('±')
            || tolerance_trimmed.starts_with("+/-")
            || (tolerance_rest.starts_with(char::is_whitespace)
                && tolerance_trimmed.starts_with(['+', '-', '−']));
        if explicit_tolerance_marker && tolerance.is_none() {
            let mut candidate = characteristic(
                line,
                page,
                token.start,
                line.len(),
                if kind == DrawingDimensionKind::Unknown {
                    DrawingDimensionKind::Linear
                } else {
                    kind
                },
                Some(token.value),
                direct_unit.or(declared),
                None,
                pending_repetition.take(),
            );
            candidate.measurability = DrawingMeasurability::NeedsConfirmation;
            candidate.reasons.push(
                "Tolérance explicite non interprétable ; conserver le texte et vérifier le plan."
                    .into(),
            );
            result.push(candidate);
            break;
        }
        let has_context = LINEAR_CALLOUT_LABELS.iter().any(|word| lower_before.contains(word));
        if kind == DrawingDimensionKind::Unknown
            && (direct_unit.is_some() || tolerance.is_some() || has_context)
        {
            kind = DrawingDimensionKind::Linear;
        }
        if kind == DrawingDimensionKind::Unknown {
            index += 1;
            continue;
        }
        let end = tolerance_end.max(token.end + unit_end);
        let tail_unit = following_unit(&line[end..]).0;
        let incompatible_tolerance_units = tolerance.is_some()
            && direct_unit.zip(tail_unit).is_some_and(|(nominal, tolerance)| nominal != tolerance);
        if incompatible_tolerance_units { tolerance = None; }
        let unit = direct_unit.or(tail_unit).or_else(|| {
            (kind != DrawingDimensionKind::Angle && kind != DrawingDimensionKind::Thread)
                .then_some(declared)
                .flatten()
        });
        if kind == DrawingDimensionKind::Linear && unit == Some(DrawingUnit::Degree) {
            kind = DrawingDimensionKind::Angle;
        }
        if token.value > 0.0 || kind == DrawingDimensionKind::Angle {
            let mut candidate = characteristic(
                line,
                page,
                token.start,
                end,
                kind,
                (kind != DrawingDimensionKind::Thread).then_some(token.value),
                unit,
                tolerance,
                pending_repetition.take(),
            );
            if incompatible_tolerance_units {
                candidate.measurability = DrawingMeasurability::NeedsConfirmation;
                candidate.reasons.push("explicit_tolerance_unit_conflict: Unités explicites du nominal et de la tolérance incompatibles ; aucune limite ni conversion mixte n'est calculée.".into());
            }
            if (kind == DrawingDimensionKind::Angle) && unit != Some(DrawingUnit::Degree) {
                candidate.measurability = DrawingMeasurability::NeedsConfirmation;
                candidate
                    .reasons
                    .push("Unité angulaire non documentée.".into());
            }
            result.push(candidate);
        }
        context_start = end;
        index += 1;
        while index < tokens.len() && tokens[index].start < end {
            index += 1;
        }
        // A thread's pitch is part of its designation, not another linear dimension.
        if kind == DrawingDimensionKind::Thread
            && index < tokens.len()
            && line[context_start..tokens[index].start]
                .trim()
                .starts_with(['x', 'X', '×'])
        {
            context_start = tokens[index].end;
            index += 1;
        }
    }
    result
}

fn ends_symbol(before: &str, symbol: &str) -> bool {
    let before = before.trim_end();
    let Some(prefix) = before.strip_suffix(symbol) else {
        return false;
    };
    !prefix.chars().last().is_some_and(|c| c.is_alphanumeric())
}

fn has_geometric_symbol(text: &str) -> bool {
    text.contains(['⌖', '⏥', '⌓', '⌭', '⌯', '⊥', '∥', '⌰'])
}

fn classify_kind(before: &str, unit: Option<DrawingUnit>) -> DrawingDimensionKind {
    let lower = before.to_lowercase();
    if has_geometric_symbol(before) {
        return DrawingDimensionKind::Geometric;
    }
    if lower.contains("profondeur") || lower.contains("depth") || before.contains('↧') {
        return DrawingDimensionKind::Depth;
    }
    if ends_symbol(before, "M") || lower.contains("filetage") || lower.contains("thread") {
        return DrawingDimensionKind::Thread;
    }
    if unit == Some(DrawingUnit::Degree) || lower.contains("angle") {
        return DrawingDimensionKind::Angle;
    }
    if before.contains(['Ø', 'ø', '⌀', 'φ'])
        || lower.contains("diamètre")
        || lower.contains("diametre")
        || lower.contains("diameter")
    {
        return DrawingDimensionKind::Diameter;
    }
    if ends_symbol(before, "R")
        || ends_symbol(before, "r")
        || lower.contains("rayon")
        || lower.contains("radius")
    {
        return DrawingDimensionKind::Radius;
    }
    DrawingDimensionKind::Unknown
}

fn characteristic(
    line: &str,
    page: Option<u32>,
    start: usize,
    end: usize,
    kind: DrawingDimensionKind,
    nominal: Option<f64>,
    unit: Option<DrawingUnit>,
    tolerance: Option<DrawingTolerance>,
    repetition: Option<u32>,
) -> DrawingCharacteristic {
    let (measurability, reasons) = interpretation_assessment(kind, unit, tolerance.is_some());
    DrawingCharacteristic {
        id: String::new(),
        label: line.trim().to_owned(),
        kind,
        nominal,
        unit,
        unit_context: None,
        tolerance,
        repetition,
        source: DrawingSource {
            exact_text: line.into(),
            page,
            bbox: None,
            confidence: None,
            method: "explicit_text".into(),
            text_start: Some(start),
            text_end: Some(end),
            pdf_bbox: None,
            word_ids: Vec::new(),
            interpretation_text: None,
        },
        measurability,
        reasons,
        interpretation_notes: Vec::new(),
        confirmed: false,
        measurement_id: None,
        relations: Vec::new(),
    }
}

fn interpretation_assessment(
    kind: DrawingDimensionKind,
    unit: Option<DrawingUnit>,
    has_tolerance: bool,
) -> (DrawingMeasurability, Vec<String>) {
    let mut reasons = Vec::new();
    let mut measurability = DrawingMeasurability::PlanarCandidate;
    match kind {
        DrawingDimensionKind::Depth => {
            measurability = DrawingMeasurability::NotMeasurable2d;
            reasons.push(
                "La profondeur nécessite une observation ou une mesure hors du plan image.".into(),
            );
        }
        DrawingDimensionKind::Thread => {
            measurability = DrawingMeasurability::NotMeasurable2d;
            reasons.push("Le contrôle complet d'un filetage nécessite une méthode dédiée, non une seule image 2D.".into());
        }
        DrawingDimensionKind::Geometric => {
            measurability = DrawingMeasurability::NotMeasurable2d;
            reasons.push(
                "Tolérance géométrique : cadre, références et méthode de contrôle à interpréter."
                    .into(),
            );
        }
        DrawingDimensionKind::Unknown => {
            measurability = DrawingMeasurability::NeedsConfirmation;
            reasons.push("Type de caractéristique non déterminé par le texte.".into());
        }
        _ => reasons
            .push("Vue, visibilité des bords et recalage à vérifier sur l'image réelle.".into()),
    }
    if unit.is_none() {
        if measurability == DrawingMeasurability::PlanarCandidate {
            measurability = DrawingMeasurability::NeedsConfirmation;
        }
        reasons.push("Unité non spécifiée ; aucune unité mm implicite.".into());
    }
    if kind == DrawingDimensionKind::Angle && unit != Some(DrawingUnit::Degree) {
        measurability = DrawingMeasurability::NeedsConfirmation;
        reasons
            .push("Une cote angulaire exige une unité en degrés explicitement justifiée.".into());
    } else if kind != DrawingDimensionKind::Angle && unit == Some(DrawingUnit::Degree) {
        if measurability == DrawingMeasurability::PlanarCandidate {
            measurability = DrawingMeasurability::NeedsConfirmation;
        }
        reasons
            .push("L'unité angulaire est incompatible avec cette caractéristique métrique.".into());
    }
    if !has_tolerance {
        reasons.push(
            "Tolérance non spécifiée ou non interprétée ; verdict de conformité indisponible."
                .into(),
        );
    }
    (measurability, reasons)
}

fn parse_tolerance(line: &str, nominal: Number, from: usize) -> (Option<DrawingTolerance>, usize) {
    let rest = &line[from..];
    let trimmed = rest.trim_start();
    let offset = from + rest.len() - trimmed.len();
    let symmetric_len = if trimmed.starts_with('±') {
        '±'.len_utf8()
    } else if trimmed.starts_with("+/-") {
        3
    } else {
        0
    };
    if symmetric_len > 0 {
        let suffix = &trimmed[symmetric_len..];
        if let Some(value) = numbers(suffix).first().copied() {
            if suffix[..value.start].trim().is_empty() {
                let end = offset + symmetric_len + value.end;
                let lower = nominal.value - value.value;
                let upper = nominal.value + value.value;
                if lower.is_finite() && upper.is_finite() {
                    return (
                        Some(DrawingTolerance {
                            lower_limit: lower,
                            upper_limit: upper,
                            kind: DrawingToleranceKind::Symmetric,
                            source_text: line[offset..end].into(),
                        }),
                        end,
                    );
                }
            }
        }
        return (None, nominal.end);
    }
    if !trimmed.starts_with(['+', '-', '−']) {
        return (None, nominal.end);
    }
    let values = numbers(trimmed);
    if values.len() < 2 {
        return (None, nominal.end);
    }
    let first = values[0];
    let second = values[1];
    let first_sign = trimmed[..first.start].trim();
    let raw_between = &trimmed[first.end..second.start];
    if !raw_between
        .chars()
        .any(|c| c.is_whitespace() || c == '/' || c == '|')
    {
        // Reject dates and arithmetic such as 2026-10-30 or 10-1-2.
        return (None, nominal.end);
    }
    let between = raw_between.trim();
    let second_sign = between.trim_start_matches(['/', '|']).trim();
    let signed = |sign: &str, value: f64| match sign {
        "+" => Some(value),
        "-" | "−" => Some(-value),
        _ => None,
    };
    let (Some(a), Some(b)) = (
        signed(first_sign, first.value),
        signed(second_sign, second.value),
    ) else {
        return (None, nominal.end);
    };
    let lower = nominal.value + a.min(b);
    let upper = nominal.value + a.max(b);
    let end = offset + second.end;
    if !lower.is_finite() || !upper.is_finite() {
        return (None, nominal.end);
    }
    (
        Some(DrawingTolerance {
            lower_limit: lower,
            upper_limit: upper,
            kind: DrawingToleranceKind::Deviations,
            source_text: line[offset..end].into(),
        }),
        end,
    )
}

fn explicit_limits(
    line: &str,
    page: Option<u32>,
    declared: Option<DrawingUnit>,
) -> Option<DrawingCharacteristic> {
    let words = line.split_whitespace().collect::<Vec<_>>();
    let marker_number = |marker: &str| -> Option<Number> {
        let start = words
            .iter()
            .position(|word| word.trim_matches([':', '=']).eq_ignore_ascii_case(marker))?;
        let word = *words.get(start + 1)?;
        let token = numbers(word).first().copied()?;
        (token.start == 0).then_some(token)
    };
    let minimum = marker_number("MIN")?.value;
    let maximum = marker_number("MAX")?.value;
    if minimum < 0.0 || maximum < minimum {
        return None;
    }
    let tokens = numbers(line);
    let repetition = tokens.first().and_then(|count| {
        let suffix = line[count.end..].trim_start();
        let named = suffix.to_ascii_lowercase();
        let explicit_prefix = suffix.strip_prefix(['x', 'X', '×']).is_some_and(|rest|
            rest.trim_start().starts_with(['Ø', 'ø', '⌀', 'φ', 'R', 'M']))
            || named.starts_with("trous ") || named.starts_with("holes ");
        (explicit_prefix && count.value >= 1.0 && count.value.fract() == 0.0
            && count.value <= u32::MAX as f64).then_some(count.value as u32)
    });
    let explicit_units: Vec<_> = tokens.iter().filter_map(|number| following_unit(&line[number.end..]).0).collect();
    if explicit_units.first().is_some_and(|first| explicit_units.iter().any(|unit| unit != first)) {
        let mut candidate = characteristic(line, page, 0, line.len(), DrawingDimensionKind::Linear,
            None, explicit_units.first().copied(), None, repetition);
        candidate.measurability = DrawingMeasurability::NeedsConfirmation;
        candidate.reasons.push("explicit_tolerance_unit_conflict: Unités explicites MIN/MAX incompatibles ; aucune limite ni conversion mixte n'est calculée.".into());
        return Some(candidate);
    }
    let unit = explicit_units.first().copied().or(declared);
    let kind = match classify_kind(line, unit) {
        DrawingDimensionKind::Unknown => DrawingDimensionKind::Linear,
        value => value,
    };
    Some(characteristic(
        line,
        page,
        0,
        line.len(),
        kind,
        None,
        unit,
        Some(DrawingTolerance {
            lower_limit: minimum,
            upper_limit: maximum,
            kind: DrawingToleranceKind::ExplicitLimits,
            source_text: line.into(),
        }),
        repetition,
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn outlined_diameter_requires_a_unique_same_path_ring_and_slash() {
        let xml = r#"<html><body><doc><page width="200" height="120">
            <line xMin="10" yMin="10" xMax="100" yMax="28">
              <word xMin="10" yMin="10" xMax="20" yMax="28">4</word>
              <word xMin="28" yMin="10" xMax="100" yMax="28">Lamages</word>
            </line>
            <line xMin="124" yMin="10" xMax="134" yMax="28">
              <word xMin="124" yMin="10" xMax="134" yMax="28">4</word>
            </line>
          </page></doc></body></html>"#;
        let layout = crate::dper_pdf_layout::parse_bbox_layout(xml).unwrap();
        let ring = (0..=32).map(|i| {
            let angle = i as f64 * std::f64::consts::TAU / 32.0;
            format!("{} {:.4} {:.4}", if i == 0 { "M" } else { "L" },
                    112.0 + 4.0 * angle.cos(), 19.0 + 4.0 * angle.sin())
        }).collect::<Vec<_>>().join(" ");
        let run = |path: &str| {
            let svg = format!(r#"<svg width="200pt" height="120pt" viewBox="0 0 200 120"><path d="{path}"/></svg>"#);
            let mut plan = super::from_pdf_layout(layout.clone(), "outlined-diameter.pdf");
            super::append_vector_diameters(&mut plan, |page| {
                crate::dper_pdf_geometry::parse_svg_geometry(&svg, page)
            });
            plan.characteristics.into_iter().find(|row| row.source.method == "pdf_bbox_layout_vector_diameter")
        };
        let row = run(&format!("M 111 14 L 113 24 {ring}")).unwrap();
        assert_eq!(row.kind, super::DrawingDimensionKind::Diameter);
        assert_eq!(row.nominal, Some(4.0));
        assert_eq!(row.repetition, Some(4));
        assert_eq!(row.label, "4 Lamages Ø4");
        assert_eq!(row.source.exact_text, "4 Lamages 4");
        assert_eq!(row.source.word_ids.len(), 3);
        assert!(!row.confirmed);
        assert!(run(&ring).is_none());
        assert!(run(&format!("M 108 14 L 110 24 {ring}")).is_none());
    }

    use super::*;

    struct SyntheticSource(std::path::PathBuf);

    impl SyntheticSource {
        fn create() -> Self {
            use std::io::Write;
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("dper-drawing-source-test-{}-{stamp}.bin", std::process::id()));
            let mut source = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
            source.write_all(b"synthetic source bytes").unwrap();
            Self(path)
        }
    }

    impl Drop for SyntheticSource {
        fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
    }

    #[test]
    fn stable_file_analysis_binds_all_extraction_results_to_the_actual_source() {
        let source = SyntheticSource::create();
        let plan = analyze_stable_path(&source.0, |_| {
            let mut parsed = parse_text_plan("Ø4 ±0.1 mm", "synthetic extraction");
            parsed.source_file = Some("untrusted prior path.pdf".into());
            Ok(parsed)
        }).unwrap();
        assert_eq!(plan.source_file.as_deref(), Some(source.0.to_string_lossy().as_ref()));
        assert_eq!(plan.source_fingerprint,
            Some(crate::dper_source::fingerprint_bytes(b"synthetic source bytes")));
    }

    #[test]
    fn changing_source_during_extraction_refuses_the_plan() {
        let source = SyntheticSource::create();
        let result = analyze_stable_path(&source.0, |path| {
            std::fs::write(path, b"different source bytes").unwrap();
            Ok(parse_text_plan("Ø4 ±0.1 mm", "synthetic extraction"))
        });
        assert!(result.unwrap_err().contains("changé pendant l'analyse"));
    }

    #[test]
    fn text_and_reference_reconstruction_do_not_claim_a_current_file_fingerprint() {
        let plan = parse_text_plan("Ø4 ±0.1 mm", "unread.pdf");
        assert!(plan.source_fingerprint.is_none());
        let reference = ReferenceDocument::new(Path::new("unread.pdf"), "Ø4 ±0.1 mm".into(), Vec::new());
        assert!(from_reference_document(&reference).source_fingerprint.is_none());
        let mut legacy = serde_json::to_value(plan).unwrap();
        legacy.as_object_mut().unwrap().remove("source_fingerprint");
        let restored: DrawingControlPlan = serde_json::from_value(legacy).unwrap();
        assert!(restored.source_fingerprint.is_none());
    }

    #[test]
    fn llt_pln_001_01_raster_nominal_keeps_source_text_and_position() {
        let line = reference::OcrTextLine {
            text: "21,082 (mm)".into(),
            bbox: reference::ReferenceOcrBox {
                left: 64, top: 102, width: 16, height: 137, image_width: 637, image_height: 439,
            },
            confidence: Some(92.0),
        };
        let plan = from_raster_ocr("LM2596.jpg", &line.text, std::slice::from_ref(&line));
        assert_eq!(plan.characteristics.len(), 1);
        let feature = &plan.characteristics[0];
        assert_eq!(feature.kind, DrawingDimensionKind::Linear);
        assert_eq!(feature.nominal, Some(21.082));
        assert_eq!(feature.unit, Some(DrawingUnit::Millimeter));
        assert!(feature.tolerance.is_none());
        assert!(!feature.confirmed);
        assert_eq!(feature.source.exact_text, line.text);
        assert_eq!(feature.source.page, Some(1));
        assert_eq!(feature.source.bbox.as_ref().unwrap().height, line.bbox.height);
    }

    #[test]
    fn spatial_candidates_preserve_oriented_sources_and_never_use_prose_as_dimensions() {
        let layout =
            crate::dper_pdf_layout::parse_bbox_layout(crate::dper_pdf_layout::tests::fixture())
                .unwrap();
        let plan = from_pdf_layout(layout, "generic-oriented-drawing.pdf");
        assert_eq!(plan.page_geometry.len(), 1);
        assert_eq!(plan.spatial_text_groups.len(), 5);
        assert_eq!(plan.characteristics.len(), 3);
        let horizontal = &plan.characteristics[0];
        assert_eq!(horizontal.nominal, Some(18.0));
        assert_eq!(horizontal.source.exact_text, "1 8 ±0,1");
        assert_eq!(
            horizontal.source.interpretation_text.as_deref(),
            Some("18 ±0,1")
        );
        assert!(horizontal.source.pdf_bbox.is_some());
        assert_eq!(horizontal.source.word_ids.len(), 3);
        assert_eq!(plan.characteristics[1].nominal, Some(50.8));
        assert_eq!(plan.characteristics[2].unit, Some(DrawingUnit::Millimeter));
        assert!(plan
            .characteristics
            .iter()
            .all(|candidate| !candidate.confirmed));
        assert!(plan
            .characteristics
            .iter()
            .all(|candidate| candidate.nominal != Some(8.0)));
    }

    fn mixed_callout_layout(words: &[&str]) -> DrawingControlPlan {
        let mut x = 10.0;
        let elements = words.iter().map(|word| {
            let right = x + 5.0 * word.chars().count() as f64;
            let element = format!(r#"<word xMin="{x}" yMin="20" xMax="{right}" yMax="30">{word}</word>"#);
            x = right + 2.0;
            element
        }).collect::<String>();
        let xml = format!(r#"<html><body><doc><page width="400" height="300"><flow><block>
            <line xMin="10" yMin="5" xMax="50" yMax="15">
            <word xMin="10" yMin="5" xMax="35" yMax="15">Units:</word>
            <word xMin="37" yMin="5" xMax="50" yMax="15">mm</word></line>
            <line xMin="10" yMin="20" xMax="{x}" yMax="30">{elements}</line>
            </block></flow></page></doc></body></html>"#);
        from_pdf_layout(dper_pdf_layout::parse_bbox_layout(&xml).unwrap(), "mixed-callouts.pdf")
    }

    #[test]
    fn dpm3_mixed_pdf_callouts_keep_separate_sources_and_units() {
        let plan = mixed_callout_layout(&["Ø4", "±0,1", "mm", "Longueur", "18", "mm", "Angle", "45", "±0,5", "°"]);
        let group = &plan.spatial_text_groups[1];
        let [diameter, length, angle] = plan.characteristics.as_slice() else { panic!("Expected three callouts") };
        for (feature, kind, unit, nominal, words) in [
            (diameter, DrawingDimensionKind::Diameter, DrawingUnit::Millimeter, 4.0, 0..3),
            (length, DrawingDimensionKind::Linear, DrawingUnit::Millimeter, 18.0, 3..6),
            (angle, DrawingDimensionKind::Angle, DrawingUnit::Degree, 45.0, 6..10),
        ] {
            assert_eq!((feature.kind, feature.unit, feature.nominal), (kind, Some(unit), Some(nominal)));
            assert_eq!(feature.source.word_ids, group.word_ids[words.clone()]);
            assert_eq!(feature.source.pdf_bbox, group.words[words].iter().map(|word| word.bbox).reduce(PdfBox::union));
            assert_eq!(feature.source.exact_text, group.source_text);
            assert!(!feature.confirmed);
        }
        assert_eq!(angle.tolerance.as_ref().unwrap().upper_limit, 45.5);
    }

    #[test]
    fn llt_pln_001_01_localizes_and_deduplicates_mixed_pdf_and_raster_proposals() {
        let bounds = ReferenceOcrBox {
            left: 30, top: 40, width: 95, height: 20, image_width: 640, image_height: 480,
        };
        let first = reference::OcrTextLine {
            text: "Ø4 mm".into(),
            bbox: bounds,
            confidence: Some(90.0),
        };
        let mut duplicate = first.clone();
        duplicate.text = "Ø4   mm".into();
        let mut other_location = first.clone();
        other_location.bbox.top = 160;
        let mut plain = first.clone();
        plain.text = "18 mm".into();
        plain.bbox.top = 200;
        let lines = vec![first, duplicate, other_location, plain];

        let mut mixed = mixed_callout_layout(&["Ø4", "mm"]);
        mixed.page_geometry.push(PdfPageGeometry { page: 2, width_pt: 400.0, height_pt: 300.0 });
        let original = serde_json::to_value(&mixed.characteristics[0]).unwrap();
        append_scan_proposals(&mut mixed, |page| {
            assert_eq!(page, 2);
            Ok(lines.clone())
        });
        assert_eq!(mixed.characteristics.len(), 4);
        assert_eq!(serde_json::to_value(&mixed.characteristics[0]).unwrap(), original);
        assert_eq!(mixed.characteristics[0].source.page, Some(1));
        assert!(mixed.characteristics[0].source.pdf_bbox.is_some());
        assert!(mixed.warnings.iter().any(|warning| warning.contains("Page 2 : 3")));

        let raster = from_raster_ocr("drawing.png", "Ø4 mm\nØ4 mm\n18 mm", &lines);
        assert_eq!(raster.characteristics.len(), 3);
        assert_eq!(raster.extraction_method, "local_raster_ocr_conservative");
        assert!(raster.warnings.iter().any(|warning| warning.contains("3 proposition(s) OCR")));

        for (proposals, page, method) in [
            (&mixed.characteristics[1..], 2, "pdf_page_ocr"),
            (raster.characteristics.as_slice(), 1, "ocr"),
        ] {
            assert_ne!(proposals[0].id, proposals[1].id);
            for (proposal, (nominal, top)) in proposals.iter().zip([(4.0, 40), (4.0, 160), (18.0, 200)]) {
                assert_eq!(proposal.nominal, Some(nominal));
                assert_eq!(proposal.source.page, Some(page));
                assert_eq!(proposal.source.method, method);
                assert_eq!(proposal.source.confidence, Some(90.0));
                assert_eq!(proposal.source.bbox.as_ref().unwrap().top, top);
                assert!(!proposal.confirmed);
            }
        }
    }

    #[test]
    fn mixed_pdf_scan_proposals_keep_their_page_and_require_review() {
        let mut plan = mixed_callout_layout(&["Ø4", "mm"]);
        for page in [2, 3, 4] {
            plan.page_geometry.push(PdfPageGeometry {
                page,
                width_pt: 400.0,
                height_pt: 300.0,
            });
        }
        let vector = serde_json::to_value(&plan.characteristics[0]).unwrap();
        let bounds = ReferenceOcrBox {
            left: 10, top: 20, width: 80, height: 15, image_width: 400, image_height: 300,
        };
        let line = |text: &str| reference::OcrTextLine {
            text: text.into(),
            bbox: bounds.clone(),
            confidence: Some(90.0),
        };
        let mut visited = Vec::new();
        append_scan_proposals(&mut plan, |page| {
            visited.push(page);
            match page {
                2 => Ok(vec![line("Ø4"), line("Longueur 18 mm")]),
                3 => Ok(vec![line("Page 3")]),
                4 => Err("Tesseract absent".into()),
                _ => panic!("OCR requested for a vector page"),
            }
        });
        assert_eq!(visited, [2, 3, 4]);
        assert_eq!(plan.characteristics.len(), 3);
        assert_eq!(serde_json::to_value(&plan.characteristics[0]).unwrap(), vector);
        let bare = &plan.characteristics[1];
        assert_eq!((bare.nominal, bare.unit), (Some(4.0), None));
        let scanned = &plan.characteristics[2];
        assert_eq!((scanned.nominal, scanned.unit), (Some(18.0), Some(DrawingUnit::Millimeter)));
        for feature in [bare, scanned] {
            let source = &feature.source;
            assert_eq!(source.page, Some(2));
            assert_eq!(source.confidence, Some(90.0));
            assert_eq!(source.bbox.as_ref().unwrap().left, 10);
            assert_eq!(source.method, "pdf_page_ocr");
            assert!(source.pdf_bbox.is_none() && source.word_ids.is_empty());
            assert!(!feature.confirmed && feature.measurement_id.is_none());
        }
        assert_eq!(scanned.source.exact_text, "Longueur 18 mm");
        assert!(plan.warnings.iter().any(|note| note.contains("Page 3") && note.contains("aucune cote")));
        assert!(plan.warnings.iter().any(|note| note.contains("Page 4") && note.contains("Tesseract absent")));
    }

    #[test]
    fn dpm3_mixed_pdf_callouts_suspend_partial_localization_on_ambiguous_sources() {
        for words in [
            &["Ø4", "mm", "Longueur", "18"][..],
            &["Ø4", "mm", "18mm;45°"],
            &["Ø4", "mm", "Angle", "45", "mm"],
        ] {
            let plan = mixed_callout_layout(words);
            assert!(plan.characteristics.len() >= 2, "{words:?}");
            let group = &plan.spatial_text_groups[1];
            for feature in &plan.characteristics {
                assert_eq!(feature.source.pdf_bbox, Some(group.bbox), "{words:?}");
                assert_eq!(feature.source.word_ids, group.word_ids, "{words:?}");
                assert!(!feature.confirmed);
            }
        }
    }

    #[test]
    fn raw_fragmented_digits_and_revision_letters_never_manufacture_a_nominal_or_unit() {
        for text in ["1 8 ±0,1", "5 0 , 8 ±0,15"] {
            let plan = parse_text_plan(text, "fragmented");
            assert_eq!(plan.characteristics.len(), 1);
            assert_eq!(plan.characteristics[0].nominal, None);
            assert!(plan.characteristics[0].tolerance.is_none());
        }
        assert!(parse_text_plan("Depth of the 5 vertical slots", "prose")
            .characteristics
            .is_empty());
        assert!(parse_text_plan("REV-001 B.1 M", "metadata")
            .characteristics
            .is_empty());
        let plan = parse_text_plan("12 m", "explicit-unit");
        assert_eq!(plan.characteristics[0].unit, Some(DrawingUnit::Meter));
    }

    #[test]
    fn preserves_varied_dimensions_and_explicit_units_without_tolerance() {
        let plan = parse_text_plan(
            "Ø4 mm\nR2,5 mm\nLongueur 12 cm\n45°\nProfondeur 3 mm\nM6x1",
            "plan",
        );
        assert_eq!(plan.characteristics.len(), 6);
        let kinds = plan
            .characteristics
            .iter()
            .map(|c| c.kind)
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            vec![
                DrawingDimensionKind::Diameter,
                DrawingDimensionKind::Radius,
                DrawingDimensionKind::Linear,
                DrawingDimensionKind::Angle,
                DrawingDimensionKind::Depth,
                DrawingDimensionKind::Thread
            ]
        );
        assert_eq!(plan.characteristics[2].nominal_mm(), Some(120.0));
        assert_eq!(plan.characteristics[3].nominal_mm(), None);
        assert_eq!(
            plan.characteristics[4].measurability,
            DrawingMeasurability::NotMeasurable2d
        );
        assert_eq!(plan.characteristics[5].nominal, None);
        assert!(plan
            .characteristics
            .iter()
            .all(|c| c.tolerance.is_none() && !c.confirmed && c.relations.is_empty()));
    }

    #[test]
    fn preserves_repetitions_source_lines_and_pages() {
        let text = "  4 × Ø3,5 ±0,1 mm  \u{000c}R8 mm\n[Page 4 · OCR]\nØ5 mm";
        let plan = parse_text_plan(text, "plan");
        assert_eq!(plan.characteristics.len(), 3);
        assert_eq!(plan.characteristics[0].repetition, Some(4));
        assert_eq!(plan.characteristics[0].nominal, Some(3.5));
        assert_eq!(
            plan.characteristics[0].source.exact_text,
            "  4 × Ø3,5 ±0,1 mm  "
        );
        assert_eq!(plan.characteristics[0].source.page, Some(1));
        assert_eq!(plan.characteristics[1].source.page, Some(2));
        assert_eq!(plan.characteristics[2].source.page, Some(4));
    }

    #[test]
    fn llt_pln_003_01_preserves_dimension_attributes_and_unit_provenance() {
        let text = "Units: mm / inches\nØ10 ±0.125 mm\nR8 +0.25/-0.125 mm\n45 ±0.5°\nMIN 9.875 MAX 10.125 mm\nØ4 ±0.125";
        let plan = parse_text_plan(text, "plan-attributs");
        assert_eq!(plan.characteristics.len(), 5);
        let expected = [
            ("Ø10 ±0.125 mm", DrawingDimensionKind::Diameter, Some(10.0),
             Some(DrawingUnit::Millimeter), (9.875, 10.125)),
            ("R8 +0.25/-0.125 mm", DrawingDimensionKind::Radius, Some(8.0),
             Some(DrawingUnit::Millimeter), (7.875, 8.25)),
            ("45 ±0.5°", DrawingDimensionKind::Angle, Some(45.0),
             Some(DrawingUnit::Degree), (44.5, 45.5)),
            ("MIN 9.875 MAX 10.125 mm", DrawingDimensionKind::Linear, None,
             Some(DrawingUnit::Millimeter), (9.875, 10.125)),
            ("Ø4 ±0.125", DrawingDimensionKind::Diameter, Some(4.0),
             None, (3.875, 4.125)),
        ];
        for (feature, (source, kind, nominal, unit, bounds)) in plan.characteristics.iter().zip(expected) {
            assert_eq!(feature.source.exact_text, source);
            assert_eq!(feature.source.page, Some(1));
            assert!(!feature.label.trim().is_empty());
            assert_eq!((feature.kind, feature.nominal, feature.unit), (kind, nominal, unit));
            let tolerance = feature.tolerance.as_ref().unwrap();
            assert_eq!((tolerance.lower_limit, tolerance.upper_limit), bounds);
            let evidence = feature.unit_context.as_ref().unwrap();
            assert_eq!(evidence.document.status, DrawingUnitStatus::Conflict);
            let expected_origin = if unit.is_some() { DrawingUnitOrigin::Inline }
                else { DrawingUnitOrigin::Unspecified };
            assert_eq!(evidence.origin, expected_origin);
            assert!(!feature.confirmed);
        }
        let conflict = &plan.characteristics[4];
        assert!(conflict.has_unresolved_unit_context());
        assert!(conflict.reasons.iter().any(|reason| reason.starts_with("unit_declarations_conflict:")));

        let absent = parse_text_plan("Ø4 ±0.125", "plan-sans-unite");
        let feature = &absent.characteristics[0];
        assert_eq!(feature.unit_context.as_ref().unwrap().document.status, DrawingUnitStatus::Absent);
        assert!(feature.reasons.iter().any(|reason| reason.starts_with("unit_declaration_absent:")));
        assert_eq!(feature.measurability, DrawingMeasurability::NeedsConfirmation);
        assert!(!feature.confirmed);
    }

    #[test]
    fn tolerances_are_optional_and_signed_limits_preserve_the_actual_interval() {
        let plan = parse_text_plan(
            "10 ±0,1 mm\n10 +0,2/-0,1 mm\n10 +0,1/+0,2 mm\nMIN 9,9 MAX 10,1 mm\n10 mm",
            "plan",
        );
        assert_eq!(plan.characteristics.len(), 5);
        assert_eq!(plan.characteristics[0].limits_mm(), Some((9.9, 10.1)));
        assert_eq!(plan.characteristics[1].limits_mm(), Some((9.9, 10.2)));
        assert_eq!(plan.characteristics[2].limits_mm(), Some((10.1, 10.2)));
        assert_eq!(plan.characteristics[3].nominal, None);
        assert_eq!(plan.characteristics[3].limits_mm(), Some((9.9, 10.1)));
        assert!(plan.characteristics[4].tolerance.is_none());
    }

    #[test]
    fn missing_units_and_general_tolerances_never_become_millimetres_or_zero_tolerance() {
        let plan = parse_text_plan(
            "Ø4 ±0,1\nISO 2768-mK\nTolérances générales : à vérifier",
            "plan",
        );
        assert_eq!(plan.characteristics.len(), 1);
        assert_eq!(plan.characteristics[0].unit, None);
        assert_eq!(plan.characteristics[0].nominal_mm(), None);
        assert_eq!(
            plan.characteristics[0].measurability,
            DrawingMeasurability::NeedsConfirmation
        );
        assert_eq!(plan.warnings.len(), 4);
        let declared = parse_text_plan("Toutes les cotes en mm\nØ4", "plan");
        assert_eq!(
            declared.characteristics[0].unit,
            Some(DrawingUnit::Millimeter)
        );
        let conflict = parse_text_plan("Units: mm\nUnits: inches\nØ4", "plan");
        assert_eq!(conflict.characteristics[0].unit, None);
    }

    #[test]
    fn ignores_metadata_part_numbers_and_bare_numbers() {
        let plan = parse_text_plan("Page 2\nScale 1:2\nRévision 4\nFormat A4\nABC123\nR2C1\n2026-10-30\n42\nNote 7 : inspection", "plan");
        assert!(plan.characteristics.is_empty());
    }

    #[test]
    fn independent_inline_dimensions_do_not_inherit_the_previous_symbol_or_unit() {
        let plan = parse_text_plan("Ø4 mm R8 mm\nØ2 mm 5", "plan");
        assert_eq!(plan.characteristics.len(), 3);
        assert_eq!(plan.characteristics[1].kind, DrawingDimensionKind::Radius);
        assert!(plan.characteristics.iter().all(|c| c.nominal != Some(5.0)));
    }

    #[test]
    fn preserves_geometric_controls_as_unresolved_instead_of_inventing_relations() {
        let plan = parse_text_plan("⌖ Ø0,1 mm A B", "plan");
        assert_eq!(plan.characteristics.len(), 1);
        assert_eq!(
            plan.characteristics[0].kind,
            DrawingDimensionKind::Geometric
        );
        assert_eq!(
            plan.characteristics[0].measurability,
            DrawingMeasurability::NotMeasurable2d
        );
        assert!(plan.characteristics[0].relations.is_empty());
    }

    #[test]
    fn reference_adapter_keeps_ocr_provenance_without_trusting_legacy_mm_field_names() {
        let dimension = reference::ReferenceDimension {
            id: "ocr-9".into(),
            label: "Ø4".into(),
            nominal_mm: 4.0,
            tolerance_minus_mm: Some(0.1),
            tolerance_plus_mm: Some(0.1),
            source_text: "Ø4 ±0,1".into(),
            confirmed: true,
            measurement_id: Some(8),
            ocr_page: Some(2),
            ocr_bbox: Some(ReferenceOcrBox {
                left: 10,
                top: 20,
                width: 80,
                height: 15,
                image_width: 4000,
                image_height: 3000,
            }),
            ocr_confidence: Some(92.0),
        };
        let document = ReferenceDocument {
            source_fingerprint: None,
            source_file: "part.pdf".into(),
            source_name: "part.pdf".into(),
            extracted_text: "\u{000c}Ø4 ±0,1".into(),
            dimensions: vec![dimension],
        };
        let plan = from_reference_document(&document);
        assert_eq!(plan.characteristics.len(), 1);
        let candidate = &plan.characteristics[0];
        assert_eq!(candidate.id, "ocr-9");
        assert_eq!(candidate.unit, None);
        assert_eq!(candidate.source.page, Some(2));
        assert_eq!(candidate.source.bbox.as_ref().unwrap().left, 10);
        assert_eq!(candidate.source.confidence, Some(92.0));
        assert_eq!(candidate.measurement_id, Some(8));
        assert!(candidate.confirmed);
    }

    #[test]
    fn drawing_plan_serialization_roundtrips_optional_data_and_stable_enum_names() {
        let plan = parse_text_plan("Ø4\nMIN 9.9 MAX 10.1 mm", "part.pdf");
        let serialized = serde_json::to_string(&plan).unwrap();
        assert!(serialized.contains("\"kind\":\"diameter\""));
        let read: DrawingControlPlan = serde_json::from_str(&serialized).unwrap();
        assert_eq!(read.schema_version, 1);
        assert_eq!(read.characteristics[0].unit, None);
        assert!(read.characteristics[0].tolerance.is_none());
        assert_eq!(read.characteristics[1].limits_mm(), Some((9.9, 10.1)));
    }

    #[test]
    fn ambiguous_multiplication_and_invalid_tolerance_stay_unresolved() {
        let plan = parse_text_plan(
            "10 × 20 mm\nMIN 11 MAX 9 mm\nØ4 ±abc 0,1 mm\n10 +0,2 mm",
            "plan",
        );
        assert_eq!(plan.characteristics.len(), 4);
        assert!(plan
            .characteristics
            .iter()
            .all(|c| c.measurability == DrawingMeasurability::NeedsConfirmation));
        assert!(plan.characteristics.iter().all(|c| c.tolerance.is_none()));
        assert!(plan.characteristics.iter().all(|c| c.repetition.is_none()));
        assert_eq!(plan.characteristics[0].nominal, None);
        assert_eq!(plan.characteristics[1].nominal, None);
        assert_eq!(plan.characteristics[2].nominal, Some(4.0));
        assert_eq!(plan.characteristics[3].nominal, Some(10.0));
    }

    #[test]
    fn angle_unit_after_tolerance_and_named_hole_repetition_are_preserved() {
        let plan = parse_text_plan("45 ±0,5°\n4 trous Ø3 mm", "plan");
        assert_eq!(plan.characteristics.len(), 2);
        assert_eq!(plan.characteristics[0].kind, DrawingDimensionKind::Angle);
        assert_eq!(plan.characteristics[0].unit, Some(DrawingUnit::Degree));
        assert_eq!(plan.characteristics[0].nominal_mm(), None);
        assert_eq!(plan.characteristics[1].repetition, Some(4));
        assert_eq!(plan.characteristics[1].nominal_mm(), Some(3.0));
    }

    #[test]
    fn repeated_identical_reference_dimensions_keep_distinct_ids_and_associations() {
        let dimension = reference::ReferenceDimension {
            id: "first".into(),
            label: "diamètre".into(),
            nominal_mm: 4.0,
            tolerance_minus_mm: Some(0.1),
            tolerance_plus_mm: Some(0.1),
            source_text: "Ø4 ±0,1 mm".into(),
            confirmed: false,
            measurement_id: Some(1),
            ocr_page: Some(1),
            ocr_bbox: None,
            ocr_confidence: None,
        };
        let mut second = dimension.clone();
        second.id = "second".into();
        second.measurement_id = Some(2);
        let document = ReferenceDocument {
            source_fingerprint: None,
            source_file: "drawing.pdf".into(),
            source_name: "drawing.pdf".into(),
            extracted_text: "Ø4 ±0,1 mm\nØ4 ±0,1 mm".into(),
            dimensions: vec![dimension, second],
        };
        let plan = from_reference_document(&document);
        assert_eq!(plan.characteristics.len(), 2);
        assert_eq!(plan.characteristics[0].id, "first");
        assert_eq!(plan.characteristics[1].id, "second");
        assert_eq!(plan.characteristics[0].measurement_id, Some(1));
        assert_eq!(plan.characteristics[1].measurement_id, Some(2));
    }

    #[test]
    fn interpretation_proposals_keep_original_evidence_and_values_and_require_confirmation() {
        let mut plan = parse_text_plan("  4 × Ø3,5 ±0,1  ", "drawing.pdf");
        plan.source_fingerprint = Some("fnv1a64:a430d84680aabd0b".into());
        plan.characteristics[0].confirmed = true;
        plan.characteristics[0].measurement_id = Some(7);
        let original = plan.characteristics[0].clone();
        let source = serde_json::to_string(&original.source).unwrap();
        let tolerance = serde_json::to_string(&original.tolerance).unwrap();
        let note = "Page 1, vue de dessus : cartouche « dimensions en mm » ; rayon selon repère A.";
        propose_interpretation(
            &mut plan,
            "drawing-1",
            DrawingDimensionKind::Radius,
            Some(DrawingUnit::Millimeter),
            note,
        )
        .unwrap();
        assert_eq!(plan.source_fingerprint.as_deref(), Some("fnv1a64:a430d84680aabd0b"));
        let feature = &plan.characteristics[0];
        assert_eq!(feature.kind, DrawingDimensionKind::Radius);
        assert_eq!(feature.unit, Some(DrawingUnit::Millimeter));
        assert_eq!(feature.nominal, original.nominal);
        assert_eq!(feature.repetition, original.repetition);
        assert_eq!(feature.measurement_id, original.measurement_id);
        assert_eq!(serde_json::to_string(&feature.source).unwrap(), source);
        assert_eq!(
            serde_json::to_string(&feature.tolerance).unwrap(),
            tolerance
        );
        assert!(!feature.confirmed);
        assert_eq!(feature.interpretation_notes.len(), 1);
        assert!(feature.interpretation_notes[0].contains("Diameter -> Radius"));
        assert!(feature.interpretation_notes[0].contains("None -> Some(Millimeter)"));
        assert!(feature.interpretation_notes[0].contains(note));
        assert_eq!(feature.measurability, DrawingMeasurability::PlanarCandidate);
        let mut legacy = serde_json::to_value(feature).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("interpretation_notes");
        let restored: DrawingCharacteristic = serde_json::from_value(legacy).unwrap();
        assert!(restored.interpretation_notes.is_empty());
    }

    #[test]
    fn interpretation_rejects_ambiguous_requests_and_keeps_unsupported_2d_types_blocked() {
        let mut plan = parse_text_plan("Ø4", "drawing");
        let original = serde_json::to_string(&plan).unwrap();
        for (id, note) in [("missing", "Page 1"), ("drawing-1", "   "), ("", "Page 1")] {
            assert!(propose_interpretation(
                &mut plan,
                id,
                DrawingDimensionKind::Diameter,
                Some(DrawingUnit::Millimeter),
                note
            )
            .is_err());
            assert_eq!(serde_json::to_string(&plan).unwrap(), original);
        }
        assert!(propose_interpretation(
            &mut plan,
            "drawing-1",
            DrawingDimensionKind::Diameter,
            None,
            &"a".repeat(2_001)
        )
        .is_err());
        plan.characteristics.push(plan.characteristics[0].clone());
        let duplicate = serde_json::to_string(&plan).unwrap();
        assert!(propose_interpretation(
            &mut plan,
            "drawing-1",
            DrawingDimensionKind::Diameter,
            Some(DrawingUnit::Millimeter),
            "Page 1"
        )
        .is_err());
        assert_eq!(serde_json::to_string(&plan).unwrap(), duplicate);
        plan.characteristics.pop();
        for kind in [
            DrawingDimensionKind::Depth,
            DrawingDimensionKind::Thread,
            DrawingDimensionKind::Geometric,
        ] {
            propose_interpretation(
                &mut plan,
                "drawing-1",
                kind,
                Some(DrawingUnit::Millimeter),
                "Page 1, détail A",
            )
            .unwrap();
            assert_eq!(
                plan.characteristics[0].measurability,
                DrawingMeasurability::NotMeasurable2d
            );
            assert!(!plan.characteristics[0].confirmed);
        }
        propose_interpretation(
            &mut plan,
            "drawing-1",
            DrawingDimensionKind::Angle,
            Some(DrawingUnit::Millimeter),
            "Page 1 : unité encore à confirmer",
        )
        .unwrap();
        assert_eq!(
            plan.characteristics[0].measurability,
            DrawingMeasurability::NeedsConfirmation
        );
        propose_interpretation(
            &mut plan,
            "drawing-1",
            DrawingDimensionKind::Angle,
            Some(DrawingUnit::Degree),
            "Page 1 : symbole degré",
        )
        .unwrap();
        assert_eq!(
            plan.characteristics[0].measurability,
            DrawingMeasurability::PlanarCandidate
        );
    }
}

