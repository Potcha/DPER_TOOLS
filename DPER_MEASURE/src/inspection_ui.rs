//! Application adapter. The application owns source pixels and native measurements.
use crate::{
    dper_inspection::{self, FrameContext, InspectionRecord},
    dper_metrology::GeometryState,
    dper_registration,
    dper_vision::InspectionGeometry,
    mcp_server::InspectionRequest,
    DperMeasureApp, Tool,
};
use eframe::egui;
use image::RgbImage;

pub(crate) struct InspectionSearch {
    pub(crate) args: crate::mcp_server::InspectFeatureArgs,
    pub(crate) drawing_binding_id: Option<String>,
    pub(crate) occurrence: Option<dper_inspection::ResolvedOccurrence>,
}

impl InspectionSearch {
    pub(crate) fn calculate(&self, workspace: &dper_inspection::InspectionWorkspace,
        image: &RgbImage, frame: &FrameContext,
        catalogs: &[crate::dper_pdf_geometry::DrawingGeometryCatalog]) -> Result<InspectionRecord, String> {
        let args = &self.args;
        let options = args.options.clone().unwrap_or_default();
        let mut record = if self.occurrence.is_some() { dper_inspection::inspect_localized_with_catalogs(
            workspace,
            image,
            frame,
            &args.feature_id,
            &args.group,
            &args.geometry_in_drawing,
            &options,
            catalogs,
            self.occurrence.clone(),
        )? } else { dper_inspection::inspect_feature_with_catalogs(
            workspace, image, frame, &args.feature_id, &args.group,
            &args.geometry_in_drawing, &options, catalogs,
        )? };
        record.drawing_binding_id.clone_from(&self.drawing_binding_id);
        Ok(record)
    }
}

impl DperMeasureApp {
    pub(crate) fn validate_dependency_sources(&self, capture_id: &str, ids: &[u64]) -> Result<(), String> {
        self.validate_dependency_sources_with_templates(capture_id, ids, &[])
    }

    pub(super) fn validate_dependency_sources_with_templates(
        &self, capture_id: &str, ids: &[u64], geometry_templates: &[u64],
    ) -> Result<(), String> {
        crate::measurement_graph::validate_sources_with_templates(
            &self.measurements, capture_id, ids, geometry_templates,
        )?;
        if ids.iter().any(|id| self.measurements.iter().any(|measurement|
            measurement.id == *id && measurement.origin.eq_ignore_ascii_case("vision"))) {
            let current = self.current_inspection();
            for id in ids.iter().filter(|id| self.measurements.iter().any(|measurement|
                measurement.id == **id && measurement.origin.eq_ignore_ascii_case("vision"))) {
                let observed = current.records.iter().any(|record| record.measurement_id == Some(*id)
                    && !record.imported && record.outcome.blocking_reasons.iter().all(|reason|
                        matches!(reason.as_str(), "calibration_missing" | "calibration_unqualified"
                            | "uncertainty_unknown" | "tolerance_missing" | "drawing_feature_unconfirmed"
                            | "drawing_binding_unreviewed" | "decision_evidence_unreviewed"
                            | "decision_evidence_changed" | "decision_evidence_invalid"
                            | "drawing_unit_context_unresolved"
                            | "drawing_occurrence_group_unassessed"
                            | "clearance_physical_conformity_unqualified"
                            | "native_diagnostic_physical_conformity_unqualified"
                            | "uncertainty_interval_overlaps_limit")));
                if !observed { return Err(format!("La source vision M{id} doit être observée de nouveau avant de servir de parent.")); }
            }
        }
        Ok(())
    }

    pub(crate) fn changed_drawing_dependency_ids(&self) -> Vec<u64> {
        let source_changed = self.current_drawing_source().is_err();
        let file_source_changed = source_changed && self.inspection.plan.as_ref()
            .is_some_and(|plan| plan.source_file.is_some());
        let scoped_registration_changed = self.inspection.registration_scope.as_ref().is_some_and(|scope|
            !self.drawing_registration_scope(&scope.view_id).is_ok_and(|current| current == *scope));
        self.inspection.records.iter().filter(|record|
            // Import already revokes pixel authority and marks derived nodes
            // stale. A historical revision can coincidentally equal a reset
            // generation; rendering it must not mutate the reopened project.
            !record.imported && (file_source_changed || scoped_registration_changed || record.drawing_binding_id.as_ref().is_some_and(|id|
                source_changed || self.validate_drawing_binding(id).is_err())
                || record.occurrence.as_ref().is_some_and(|proof| source_changed
                    || !dper_inspection::resolve_occurrence(&self.inspection, &record.feature_id,
                        &proof.member.id, &self.drawing_geometry_cache)
                        .is_ok_and(|current| proof.same_assignment(&current.proof))))
                && record.measurement_id.is_some_and(|id|
                    record.measurement_revision == Some(self.inspection.dependencies.revision(id))))
            .filter_map(|record| record.measurement_id).collect()
    }

    pub(crate) fn invalidate_changed_drawing_dependencies(&mut self) {
        let ids = self.changed_drawing_dependency_ids();
        if !ids.is_empty() {
            self.inspection.dependencies.invalidate(&self.measurements, &ids);
            self.refresh_dependency_flags();
            self.inspection_panel_cache = None;
            self.session_saved = false;
            self.document_revision = self.document_revision.wrapping_add(1);
        }
    }

    pub(crate) fn refresh_dependency_flags(&mut self) {
        self.inspection.apply_dependency_flags(&mut self.measurements);
    }

    pub(crate) fn withdraw_inspection_observation(&mut self,
        args: crate::mcp_server::WithdrawInspectionObservationArgs,
    ) -> Result<serde_json::Value, String> {
        self.inspection_guard(&args.capture_id, args.expected_revision)?;
        let justification = args.justification.trim();
        if justification.is_empty() || justification.chars().count() > 1000 {
            return Err("Expliquez le retrait de cette observation (1 à 1 000 caractères).".into());
        }
        let matches = self.inspection.records.iter().enumerate().filter(|(_, record)|
            record.capture_id == args.capture_id && record.measurement_id == Some(args.measurement_id))
            .map(|(index, _)| index).collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err("Sélectionnez une observation enregistrée unique de cette capture.".into());
        }
        let index = matches[0];
        if self.inspection.records[index].imported || self.inspection.records[index].withdrawal.is_some() {
            return Err("Cette observation est déjà historique ou écartée du contrôle.".into());
        }
        if !self.measurements.iter().any(|measurement|
            measurement.id == args.measurement_id && measurement.capture_id == args.capture_id) {
            return Err("La mesure native de cette observation est absente.".into());
        }
        let revision = self.document_revision.wrapping_add(1);
        let record = &mut self.inspection.records[index];
        record.withdrawal = Some(dper_inspection::ObservationWithdrawal {
            justification: justification.into(), document_revision: revision,
        });
        record.imported = true;
        if let Some(decision) = &mut record.decision_evidence { decision.reviewed = false; }
        // Only this observation and its descendants lose their generations.
        self.inspection.dependencies.invalidate(&self.measurements, &[args.measurement_id]);
        self.refresh_dependency_flags();
        self.inspection_panel_cache = None;
        self.session_saved = false;
        self.document_revision = revision;
        self.handle_inspection_request(InspectionRequest::GetState)
    }

    pub(crate) fn invalidate_inspection_inputs(&mut self) {
        let ids = self.measurements.iter().map(|measurement| measurement.id).collect::<Vec<_>>();
        self.inspection.dependencies.invalidate(&self.measurements, &ids);
        self.refresh_dependency_flags();
        self.inspection_panel_cache = None;
    }

    pub(crate) fn invalidate_measurement_action(&mut self, action: &crate::MeasurementHistoryAction) {
        use crate::MeasurementHistoryAction as Action;
        let ids = match action {
            Action::AddedMany { measurements, .. } | Action::RemovedMany { measurements, .. } =>
                measurements.iter().map(|(_, measurement)| measurement.id).collect(),
            Action::EditedMany { before, after, .. } => before.iter().chain(after).map(|measurement| measurement.id).collect(),
            Action::DisplayAdjusted { .. } => Vec::new(),
            Action::Added { measurement, .. } | Action::Removed { measurement, .. } => vec![measurement.id],
            Action::Cleared { measurements, .. } => measurements.iter().map(|measurement| measurement.id).collect(),
            Action::Edited { id, before, after } => {
                let material_change = before.points != after.points || before.kind != after.kind
                    || before.is_construction != after.is_construction
                    || before.drawing_variant != after.drawing_variant
                    || before.capture_id != after.capture_id || before.calibration_id != after.calibration_id
                    || before.mm_per_pixel != after.mm_per_pixel || before.mm_per_pixel_x != after.mm_per_pixel_x
                    || before.mm_per_pixel_y != after.mm_per_pixel_y
                    || before.expanded_uncertainty_mm != after.expanded_uncertainty_mm
                    || before.protocol_id != after.protocol_id || before.protocol_version != after.protocol_version
                    || before.source_measurement_ids != after.source_measurement_ids;
                if material_change { vec![*id] } else { Vec::new() }
            }
        };
        self.inspection.dependencies.invalidate(&self.measurements, &ids);
        self.refresh_dependency_flags();
        self.inspection_panel_cache = None;
    }

    pub(crate) fn ensure_dependency_deletion(&self, ids: &[u64]) -> Result<(), String> {
        if let Some(child) = self.measurements.iter().find(|measurement|
            !ids.contains(&measurement.id) && measurement.source_measurement_ids.iter().any(|id| ids.contains(id))) {
            return Err(format!("La mesure M{} dépend de cette construction/mesure ; supprimez d'abord ses descendants.", child.id));
        }
        Ok(())
    }

    pub(crate) fn install_inspection_plan(
        &mut self,
        plan: crate::dper_drawing::DrawingControlPlan,
    ) {
        self.invalidate_inspection_inputs();
        self.inspection_run = Default::default();
        let dependencies = std::mem::take(&mut self.inspection.dependencies);
        self.inspection = dper_inspection::InspectionWorkspace {
            dependencies,
            plan: Some(plan),
            ..Default::default()
        };
        self.inspection_panel_cache = None;
        self.drawing_geometry_cache.clear();
        self.session_saved = false;
        self.document_revision = self.document_revision.wrapping_add(1);
    }
    pub(crate) fn inspection_image(&self) -> Result<RgbImage, String> {
        let source = self.image.as_ref().ok_or("Aucune image active.")?;
        RgbImage::from_raw(source.width, source.height, source.rgb.clone())
            .ok_or_else(|| "Tampon image invalide.".into())
    }

    pub(crate) fn inspection_frame(&self) -> FrameContext {
        FrameContext {
            capture_id: self.capture_id.clone(),
            calibration: self.calibration.as_ref().filter(|profile| {
                self.part_identity.is_none()
                    || (!self.active_device_id.trim().is_empty() && profile.device_id == self.active_device_id
                        && !self.optical_setup.trim().is_empty() && profile.optical_setup == self.optical_setup)
            }).cloned(),
            quality_pass: self
                .quality_assessment
                .as_ref()
                .is_some_and(|quality| quality.is_exploitable),
        }
    }

    pub(crate) fn inspection_guard(&self, capture_id: &str, revision: u64) -> Result<(), String> {
        self.ensure_mcp_revision(Some(revision))?;
        if self.capture_id != capture_id {
            return Err("La capture a changé.".into());
        }
        if !self.image_is_editable() || self.mcp_mutation_blocked() {
            return Err("Figez l'image et terminez le tracé en cours avant l'inspection.".into());
        }
        Ok(())
    }

    pub(crate) fn current_inspection(&self) -> crate::dper_inspection::InspectionWorkspace {
        let mut state = self.inspection.clone();
        self.retain_current_manual_links(&mut state);
        for assignment in &mut state.occurrence_assignments {
            assignment.selected_in_session = self.validate_occurrence_assignment(assignment).is_ok();
        }
        // Skip cloning and hashing the capture when there are no observations to assess.
        if state.records.is_empty() {
            return state;
        }
        let current_catalogs = if self.current_drawing_source().is_ok() {
            self.drawing_geometry_cache.as_slice()
        } else { &[] };
        if let Ok(image) = self.inspection_image() {
            let frame = self.inspection_frame();
            let source_fingerprint = dper_inspection::fingerprint(&image);
            for record in &mut state.records {
                record.outcome = dper_inspection::assess_record_with_catalogs(
                    record,
                    &self.inspection,
                    &image,
                    &frame,
                    &self.measurements,
                    source_fingerprint,
                    current_catalogs,
                );
            }
        } else {
            for record in &mut state.records {
                record.outcome.geometry_state = GeometryState::Proposed;
                record.outcome.conformity_status =
                    crate::dper_metrology::ConformityStatus::Indeterminate;
                record
                    .outcome
                    .blocking_reasons
                    .push("source_image_missing".into());
            }
        }
        let has_pdf_source = self.inspection.plan.as_ref().is_some_and(|plan| plan.source_file.is_some());
        if !state.records.is_empty()
            && (has_pdf_source || state.records.iter().any(|record| record.drawing_binding_id.is_some()))
            && self.current_drawing_source().is_err()
        {
            // Explicit drawing-frame searches depend on the plan source too.
            // UI and MCP must expose the same source-change suspension.
            for record in &mut state.records {
                if record.outcome.geometry_state == GeometryState::Validated {
                    record.outcome.geometry_state = GeometryState::Measured;
                }
                record.outcome.conformity_status =
                    crate::dper_metrology::ConformityStatus::Indeterminate;
                record
                    .outcome
                    .blocking_reasons
                    .push("drawing_source_changed".into());
            }
        }
        state
    }

    pub(crate) fn handle_inspection_request(
        &mut self,
        request: InspectionRequest,
    ) -> Result<serde_json::Value, String> {
        match request {
            InspectionRequest::Drawing(request) => self.handle_drawing_request(request),
            InspectionRequest::PreviewControlPlan(args) => self.preview_control_plan(args),
            InspectionRequest::RecordControlPlanPreview(args) => self.record_control_plan_preview(args),
            InspectionRequest::WithdrawObservation(args) => self.withdraw_inspection_observation(args),
            InspectionRequest::ProposeInterpretation(args) => {
                self.ensure_mcp_revision(Some(args.expected_revision))?;
                if self.mcp_mutation_blocked() {
                    return Err("Terminez l'action en cours.".into());
                }
                let plan = self
                    .inspection
                    .plan
                    .as_mut()
                    .ok_or("Aucun plan de contrôle actif.")?;
                crate::dper_drawing::propose_interpretation(
                    plan,
                    &args.feature_id,
                    args.kind,
                    args.unit,
                    &args.source_note,
                )?;
                self.invalidate_inspection_inputs();
                self.inspection.registration = None;
                self.inspection.registration_scope = None;
                self.session_saved = false;
                self.document_revision = self.document_revision.wrapping_add(1);
                self.handle_inspection_request(InspectionRequest::GetState)
            }
            InspectionRequest::StartInspectionRun(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                self.start_inspection_run()?;
                Ok(serde_json::json!({
                    "capture_id": self.capture_id,
                    "document_revision": self.document_revision,
                    "inspection_run": self.inspection_run.status(),
                }))
            }
            InspectionRequest::GetState => {
                let mut current = Vec::new();
                let statuses = self.inspection.occurrence_assignments.iter().map(|assignment| {
                    let status = self.validate_occurrence_assignment(assignment);
                    if status.is_ok() { current.push(assignment); }
                    serde_json::json!({"feature_id": assignment.feature_id, "view_id": assignment.view_id,
                        "current": status.is_ok(), "reason": status.err()})
                }).collect::<Vec<_>>();
                let mut inspection = self.current_inspection();
                inspection.current_drawing_catalogs = if self.current_drawing_source().is_ok() {
                    self.drawing_geometry_cache.clone()
                } else { Vec::new() };
                let uncertainty_status = inspection.records.iter().filter(|record| record.observation_uncertainty.is_some()).map(|record| {
                    let status = self.inspection_image().and_then(|image|
                        crate::observation_uncertainty_inspection::validate_current(record, &inspection, &image,
                            &self.inspection_frame(), &self.measurements));
                    serde_json::json!({"measurement_id":record.measurement_id,"current":status.is_ok(),"reason":status.err(),
                        "physical_qualification":false})
                }).collect::<Vec<_>>();
                Ok(serde_json::json!({
                    "capture_id": self.capture_id, "document_revision": self.document_revision,
                    "drawing_occurrence_observations": crate::drawing_structure::occurrence_observations(&inspection),
                    "inspection_run": self.inspection_run.status(),
                    "characteristic_progress": crate::inspection_progress::summarize(&inspection),
                    "inspection": inspection,
                    "drawing_structure": self.inspection.plan.as_ref().map(|plan| crate::drawing_structure::structure_with_occurrences(plan, &current)),
                    "drawing_occurrence_assignment_status": statuses,
                    "observation_uncertainty_status":uncertainty_status,
                    "drawing_datum_association_status": self.inspection.datum_associations.iter().map(|association| {
                        let status = self.validate_datum_association(association);
                        serde_json::json!({"id":association.id,"current":status.is_ok(),"documentary_link_resolved":status.is_ok(),"physical_reference_resolved":false,"reason":status.err()})
                    }).collect::<Vec<_>>(),
                    "drawing_support_association_status": self.inspection.support_associations.iter().map(|association| {
                        let status = self.validate_support_association(association);
                        serde_json::json!({"feature_id": association.feature_id, "view_id": association.view_id,
                            "current": status.is_ok(), "reason": status.err()})
                    }).collect::<Vec<_>>(),
                    "drawing_view_status": self.inspection.views.iter().map(|view| {
                        let status = self.drawing_registration_scope(&view.id);
                        serde_json::json!({"view_id": view.id, "current": status.is_ok(),
                            "reason": status.err()})
                    }).collect::<Vec<_>>(),
                    "limitations": ["Assisted landmark registration; automatic drawing-to-photo matching is not implemented.",
                        "Native endpoint diagnostics verify bounded visible supports; physical qualification remains independent.",
                        "Software contour validation is distinct from physical qualification and conformity."]
                }))
            }
            InspectionRequest::InstallPlan {
                plan,
                expected_revision,
            } => {
                self.ensure_mcp_revision(Some(expected_revision))?;
                if self.mcp_mutation_blocked() {
                    return Err("Terminez l'action en cours.".into());
                }
                self.install_inspection_plan(plan);
                // A new plan must not leave associations to the previous drawing active.
                self.reference_document = None;
                self.handle_inspection_request(InspectionRequest::GetState)
            }
            InspectionRequest::Register(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                if self.inspection.plan.is_none() {
                    return Err("Importez d'abord un plan de contrôle.".into());
                }
                if args.correspondences.len() > 64 {
                    return Err("64 repères au maximum.".into());
                }
                let image = self.inspection_image()?;
                for pair in &args.correspondences {
                    if pair.image.x < 0.0
                        || pair.image.y < 0.0
                        || pair.image.x >= image.width() as f64
                        || pair.image.y >= image.height() as f64
                    {
                        return Err("Un repère sort de l'image source.".into());
                    }
                }
                let report = dper_registration::register_similarity(
                    &args.correspondences,
                    args.maximum_error_px,
                )?;
                let scope = args
                    .drawing_view_id
                    .as_deref()
                    .map(|id| self.drawing_registration_scope(id))
                    .transpose()?;
                if let Some(scope) = &scope {
                    let bounds = self
                        .inspection
                        .views
                        .iter()
                        .find(|view| view.id == scope.view_id)
                        .unwrap()
                        .bounds;
                    if args.correspondences.iter().any(|pair| {
                        pair.plan.x < bounds.x_min
                            || pair.plan.x > bounds.x_max
                            || pair.plan.y < bounds.y_min
                            || pair.plan.y > bounds.y_max
                    }) {
                        return Err("Un repère plan sort de la vue PDF sélectionnée.".into());
                    }
                }
                self.invalidate_inspection_inputs();
                self.inspection.registration = Some(report);
                self.inspection.registration_scope = scope;
                self.inspection.registration_capture_id = Some(self.capture_id.clone());
                self.inspection.registration_fingerprint =
                    Some(dper_inspection::fingerprint(&image));
                // Keep the evidence behind existing native measurements, while
                // permanently retiring its authority under the old registration.
                for record in &mut self.inspection.records {
                    record.imported = true;
                    if let Some(decision) = &mut record.decision_evidence {
                        decision.reviewed = false;
                    }
                }
                self.refresh_dependency_flags();
                self.session_saved = false;
                self.document_revision = self.document_revision.wrapping_add(1);
                self.handle_inspection_request(InspectionRequest::GetState)
            }
            InspectionRequest::Inspect(args) => self.perform_inspection(args, None, None),
            InspectionRequest::ProposeCircleLandmarkMatches(args) => self.propose_observed_circle_matches(args, false),
            InspectionRequest::ProposeImageCircleLandmarkMatches(args) => {
                self.propose_observed_circle_matches(args.into(), true)
            }
            InspectionRequest::RegisterImageCircleLandmarks(args) => {
                self.register_observed_circle_landmarks(args)
            }
            InspectionRequest::InspectClearance(args) => self.perform_clearance(args),
            InspectionRequest::InspectNativeDiagnostic(args) => self.perform_native_diagnostic(args),
            InspectionRequest::ApplyObservationUncertainty(args) => self.apply_observation_uncertainty(args),
            InspectionRequest::InspectLineIntersection(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                let image = self.inspection_image()?;
                let diagnostic = crate::dper_vision::inspect_line_intersection(&image, &args.searches)?;
                Ok(serde_json::json!({
                    "capture_id": args.capture_id,
                    "document_revision": args.expected_revision,
                    "image_fingerprint": dper_inspection::fingerprint(&image),
                    "image_quality_exploitable": self.inspection_frame().quality_pass,
                    "diagnostic": diagnostic,
                }))
            }
            InspectionRequest::PreviewPlanarRectification(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                let source = self.inspection_image()?;
                let (preview, diagnostic) = crate::planar_perspective::preview(&source, &args.perspective)?;
                let (width, height) = preview.dimensions();
                let png = crate::mcp_server::encode_rgb_png_base64(preview)
                    .map_err(|error| format!("Encodage PNG impossible : {error}"))?;
                Ok(serde_json::json!({
                    "capture_id": args.capture_id,
                    "document_revision": args.expected_revision,
                    "image_fingerprint": format!("{:016x}", dper_inspection::fingerprint(&source)),
                    "width_px": width,
                    "height_px": height,
                    "metric_calibration": false,
                    "diagnostic": diagnostic,
                    "png_base64": png,
                }))
            }
            InspectionRequest::InspectPolygonContour(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                let image = self.inspection_image()?;
                let diagnostic = crate::dper_vision::inspect_polygon_contour(
                    &image,
                    &args.guide,
                    args.search_radius_px,
                )?;
                Ok(serde_json::json!({
                    "capture_id": args.capture_id,
                    "document_revision": args.expected_revision,
                    "image_fingerprint": format!("{:016x}", dper_inspection::fingerprint(&image)),
                    "image_quality_exploitable": self.inspection_frame().quality_pass,
                    "diagnostic": diagnostic,
                }))
            }
            InspectionRequest::InspectSeparatedPolygonContours(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                let image = self.inspection_image()?;
                let components = crate::dper_vision::inspect_separated_polygon_contours(
                    &image, &args.guides, args.search_radius_px,
                )?;
                Ok(serde_json::json!({
                    "capture_id": args.capture_id,
                    "document_revision": args.expected_revision,
                    "image_fingerprint": format!("{:016x}", dper_inspection::fingerprint(&image)),
                    "image_quality_exploitable": self.inspection_frame().quality_pass,
                    "components": components,
                }))
            }
            InspectionRequest::InspectStraightEdgeEndpoints(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                let image = self.inspection_image()?;
                let diagnostic = crate::dper_vision::inspect_straight_edge_endpoints(&image, &args.search)?;
                Ok(serde_json::json!({
                    "capture_id": args.capture_id,
                    "document_revision": args.expected_revision,
                    "image_fingerprint": format!("{:016x}", dper_inspection::fingerprint(&image)),
                    "image_quality_exploitable": self.inspection_frame().quality_pass,
                    "diagnostic": diagnostic,
                }))
            }
            InspectionRequest::InspectVisibleStraightJoint(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                let image = self.inspection_image()?;
                let diagnostic = crate::dper_vision::inspect_visible_straight_joint(&image, &args.search)?;
                Ok(serde_json::json!({
                    "capture_id": args.capture_id,
                    "document_revision": args.expected_revision,
                    "image_fingerprint": format!("{:016x}", dper_inspection::fingerprint(&image)),
                    "image_quality_exploitable": self.inspection_frame().quality_pass,
                    "diagnostic": diagnostic,
                }))
            }
            InspectionRequest::InspectArcEndpoints(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                let image = self.inspection_image()?;
                let diagnostic = crate::dper_vision::inspect_arc_endpoints(&image, &args.search)?;
                Ok(serde_json::json!({
                    "capture_id": args.capture_id,
                    "document_revision": args.expected_revision,
                    "image_fingerprint": format!("{:016x}", dper_inspection::fingerprint(&image)),
                    "image_quality_exploitable": self.inspection_frame().quality_pass,
                    "diagnostic": diagnostic,
                }))
            }
            InspectionRequest::InspectVisibleCircularJoint(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                let image = self.inspection_image()?;
                let diagnostic = crate::dper_vision::inspect_visible_circular_joint(&image, &args.search)?;
                Ok(serde_json::json!({
                    "capture_id": args.capture_id,
                    "document_revision": args.expected_revision,
                    "image_fingerprint": format!("{:016x}", dper_inspection::fingerprint(&image)),
                    "image_quality_exploitable": self.inspection_frame().quality_pass,
                    "diagnostic": diagnostic,
                }))
            }
            InspectionRequest::InspectVisibleContourSpans(args) => {
                self.inspection_guard(&args.capture_id, args.expected_revision)?;
                let image = self.inspection_image()?;
                let spans = crate::dper_vision::inspect_visible_contour_spans(
                    &image, &args.guides, args.search_radius_px,
                )?;
                Ok(serde_json::json!({
                    "capture_id": args.capture_id,
                    "document_revision": args.expected_revision,
                    "image_fingerprint": format!("{:016x}", dper_inspection::fingerprint(&image)),
                    "image_quality_exploitable": self.inspection_frame().quality_pass,
                    "spans": spans,
                }))
            }
        }
    }

    pub(crate) fn validate_inspection_search(&self, search: &InspectionSearch) -> Result<(), String> {
        let args = &search.args;
        self.inspection_guard(&args.capture_id, args.expected_revision)?;
        if let Some(scope) = &self.inspection.registration_scope {
            if self.drawing_registration_scope(&scope.view_id)? != *scope {
                return Err("Le périmètre du recalage a changé ; redéfinissez la vue et le recalage.".into());
            }
        }
        if search.drawing_binding_id.is_none() && search.occurrence.is_none()
            && self
                .inspection
                .bindings
                .iter()
                .any(|binding| binding.candidate.feature_id == args.feature_id)
        {
            return Err("Cette caractéristique possède une association au plan ; utilisez inspect_bound_feature.".into());
        }
        self.validate_dependency_sources(&args.capture_id, &args.source_measurement_ids)?;
        if self.part_identity.is_some() {
            if self.inspection.registration_scope.is_none() {
                return Err("Identifiez et recalez la vue du plan pour cette capture de la pièce.".into());
            }
            if self.inspection_frame().calibration.is_none() {
                return Err("Aucun étalonnage applicable à la caméra et au grossissement de cette capture.".into());
            }
        }
        Ok(())
    }

    pub(crate) fn perform_inspection(
        &mut self,
        args: crate::mcp_server::InspectFeatureArgs,
        drawing_binding_id: Option<String>,
        occurrence: Option<dper_inspection::ResolvedOccurrence>,
    ) -> Result<serde_json::Value, String> {
        let search = InspectionSearch { args, drawing_binding_id, occurrence };
        self.validate_inspection_search(&search)?;
        let image = self.inspection_image()?;
        let frame = self.inspection_frame();
        let mut record = search.calculate(&self.inspection, &image, &frame, &self.drawing_geometry_cache)?;
        let args = search.args;
        if let Some(proof) = &mut record.occurrence {
            proof.preview_revision = if args.commit { args.expected_revision } else { args.expected_revision.wrapping_add(1) };
            proof.source_measurement_ids = args.source_measurement_ids.clone();
        }
        if args.commit && record.occurrence.is_some() {
            let matches = |preview: &InspectionRecord, batch: bool| {
                let mut proof = record.occurrence.clone();
                if batch {
                    if let (Some(proof), Some(previous)) = (&mut proof, &preview.occurrence) {
                        proof.preview_revision = previous.preview_revision;
                    }
                }
                !preview.imported && preview.measurement_id.is_none()
                    && preview.occurrence == proof
                    && preview.feature_id == record.feature_id && preview.group == record.group
                    && preview.capture_id == record.capture_id && preview.source_fingerprint == record.source_fingerprint
                    && preview.calibration_fingerprint == record.calibration_fingerprint
                    && serde_json::to_value(&preview.vision_options).ok() == serde_json::to_value(&record.vision_options).ok()
                    && serde_json::to_value(&preview.result).ok() == serde_json::to_value(&record.result).ok()
            };
            let last_was_batched = self.control_plan_previews.as_ref()
                .is_some_and(|batch| batch.last_preview_revision == Some(args.expected_revision));
            let recent = self.inspection.records.last()
                .filter(|preview| !last_was_batched && matches(preview, false));
            let context = if recent.is_none() && self.control_plan_previews.is_some() {
                self.observation_context().ok()
            } else {
                None
            };
            let preview = recent.or_else(|| context.as_ref().and_then(|context|
                self.current_control_plan_previews(context).iter().find(|preview| matches(preview, true))));
            let previous = preview.and_then(|preview| preview.occurrence.as_ref())
                .ok_or("Prévisualisez cette occurrence avec les mêmes réglages et sources avant l'enregistrement.")?;
            record.occurrence.as_mut().unwrap().preview_revision = previous.preview_revision;
        }
        if args.commit {
            if matches!(record.result.geometry, InspectionGeometry::Line { .. }) {
                return Err("Cette méthode ajuste le support de la droite, sans mesurer ses extrémités. L'engagement d'une longueur est suspendu.".into());
            }
            // Retain the robust observed fit exactly; contour samples stay in evidence.
            let label = format!("{} · {}", record.group, record.target_label());
            let measurement = self.add_measurement_with_construction(Tool::Circle, record.measurement_points.clone(), Some(label),
            self.capture_id.clone(), frame.calibration.as_ref().map(|profile| profile.id.clone()), self.mm_per_pixel,
            "vision".into(), Some("Directional subpixel contour; robust fit; software evidence in inspection state; physical qualification pending.".into()), false, args.source_measurement_ids);
            record.measurement_revision = Some(self.inspection.dependencies.revision(measurement.id));
            record.measurement_id = Some(measurement.id);
        }
        Ok(self.store_inspection_record(record, &image, &frame))
    }

    pub(crate) fn store_inspection_record(&mut self, mut record: InspectionRecord,
        image: &RgbImage, frame: &FrameContext) -> serde_json::Value {
        record.outcome = dper_inspection::assess_record_with_catalogs(
            &record,
            &self.inspection,
            image,
            frame,
            &self.measurements,
            dper_inspection::fingerprint(image),
            &self.drawing_geometry_cache,
        );
        // Retain bounded history without silently deleting native measurements.
        self.inspection.records.push(record.clone());
        if self.inspection.records.len() > 1000 {
            self.inspection.records.remove(0);
        }
        self.session_saved = false;
        self.document_revision = self.document_revision.wrapping_add(1);
        serde_json::json!({"document_revision": self.document_revision, "record": record})
    }

    pub(crate) fn inspection_audit_notes(&self) -> String {
        let state = self.current_inspection();
        if state.records.is_empty() {
            return String::new();
        }
        let mut lines = vec!["INSPECTION AUTOMATISEE - validation logicielle des contours; qualification physique et U de mesure requises pour la conformite.".to_owned()];
        for record in state.records {
            let object = record
                .measurement_id
                .map(|id| format!("M{id}"))
                .unwrap_or_else(|| "Aperçu".into());
            let value = record
                .value_mm
                .map(|value| format!("{value:.4} mm"))
                .unwrap_or_else(|| "valeur non établie".into());
            lines.extend(crate::inspection_decision_presentation::details(&record, state.plan.as_ref()));
            lines.push(format!(
                "{} / {} / {} : {}; géométrie {}; conformité {}; {}",
                record.group,
                record.target_label(),
                object,
                value,
                record.outcome.geometry_state.label(),
                record.outcome.conformity_status.label(),
                record
                    .outcome
                    .blocking_reasons
                    .iter()
                    .map(|reason| crate::dper_metrology::reason_label(reason))
                    .collect::<Vec<_>>()
                    .join(" ; ")
            ));
        }
        lines.join("\n")
    }

    fn inspection_presentation_key(&self) -> String {
        format!("{}:{:?}", self.drawing_source_cache_key(), self.current_drawing_source())
    }

    fn native_review_guard(&self, revision: u64) -> Result<(), String> {
        self.ensure_mcp_revision(Some(revision))?;
        if self.mcp_mutation_blocked() { return Err("Terminez l'action en cours avant la revue.".into()); }
        let plan = self.inspection.plan.as_ref().ok_or("Aucun plan actif.")?;
        if plan.source_file.is_some() { self.current_drawing_source()?; }
        Ok(())
    }

    // Review is an explicit human UI action, never granted by an MCP selection.
    fn review_native_binding(&mut self, id: &str, reviewed: bool, revision: u64) -> Result<(), String> {
        self.native_review_guard(revision)?;
        self.validate_drawing_binding(id)?;
        let selection = self.inspection.bindings.iter_mut().find(|item| item.candidate.id == id)
            .ok_or("Association absente.")?;
        selection.reviewed = reviewed;
        self.inspection_panel_cache = None;
        self.session_saved = false;
        self.document_revision = self.document_revision.wrapping_add(1);
        Ok(())
    }

    fn review_native_feature(&mut self, id: &str, confirmed: bool, revision: u64) -> Result<(), String> {
        self.native_review_guard(revision)?;
        let plan = self.inspection.plan.as_ref().ok_or("Aucun plan actif.")?;
        if plan.characteristics.iter().filter(|item| item.id == id).count() != 1 {
            return Err("Caractéristique absente ou ambiguë.".into());
        }
        let ids = self.inspection.records.iter().filter(|record| record.feature_id == id)
            .filter_map(|record| record.measurement_id).collect::<Vec<_>>();
        self.inspection.dependencies.invalidate(&self.measurements, &ids);
        self.refresh_dependency_flags();
        self.inspection_panel_cache = None;
        self.inspection.plan.as_mut().unwrap().characteristics.iter_mut()
            .find(|item| item.id == id).unwrap().confirmed = confirmed;
        self.session_saved = false;
        self.document_revision = self.document_revision.wrapping_add(1);
        Ok(())
    }

    pub(crate) fn control_plan_page_panel(&mut self, ui: &mut egui::Ui) {
        let Some(batch) = &self.control_plan_previews else {
            return;
        };
        let page = &batch.page;
        let current = page.revision == self.document_revision && self.current_drawing_source().is_ok();
        let targets = if current { self.control_plan_review_targets() } else { Vec::new() };
        let mut selected = None;
        egui::CollapsingHeader::new("Dernière page d’aperçus")
            .default_open(true)
            .show(ui, |ui| {
                if !current {
                    ui.label("Page expirée. Relancez les aperçus avec les sources courantes.");
                    return;
                }
                let failed = page.jobs.iter().filter(|job| job.error.is_some()).count();
                ui.label(format!("{} aperçu(s) · {failed} échec(s) · {} en attente",
                    page.jobs.len() - failed, page.pending));
                ui.weak("L’enregistrement d’une observation exige une action explicite.");
                for job in &page.jobs {
                    let label = match &job.occurrence_id {
                        Some(occurrence) => format!("{} · {occurrence}", job.feature_id),
                        None => job.feature_id.clone(),
                    };
                    if let Some(error) = &job.error {
                        ui.label(format!("{label} · Échec de l’aperçu"));
                        ui.weak(error);
                    } else if let Some((feature, occurrence, target_label)) = targets.iter().find(
                        |(feature, occurrence, _)| feature == &job.feature_id && occurrence == &job.occurrence_id,
                    ) {
                        if ui.button(format!("Examiner l’aperçu · {target_label}")).clicked() {
                            selected = Some((feature.clone(), occurrence.clone()));
                        }
                    }
                }
                if !page.blocked.is_empty() {
                    ui.collapsing("Caractéristiques hors de cette recherche", |ui| {
                        for job in &page.blocked {
                            ui.label(format!("{} · {}", job.feature_id, job.reason));
                        }
                    });
                }
            });
        if let Some((feature_id, occurrence_id)) = selected {
            self.message = match self.observation_context().and_then(|context| {
                if self.current_control_plan_previews(&context).is_empty() {
                    return Err("Page expirée. Relancez les aperçus avec les sources courantes.".into());
                }
                self.prepare_guided_observation(feature_id, occurrence_id)
            }) {
                Ok(()) => "Consultez le brouillon dans Observer les contours de la photo.".into(),
                Err(error) => error,
            };
        }
    }

    pub(crate) fn automated_inspection_panel(&mut self, ui: &mut egui::Ui) {
        self.drawing_geometry_panel(ui);
        self.inspection_plan_editor_panel(ui);
        self.inspection_observation_panel(ui);
        self.clearance_panel(ui);
        self.integrated_observation_panel(ui);
        self.inspection_decision_panel(ui);
        if self.inspection.plan.is_none() && self.inspection.records.is_empty() {
            return;
        }
        if self
            .inspection_panel_cache
            .as_ref()
            .is_none_or(|(revision, source_key, _)| {
                *revision != self.document_revision
                    || source_key != &self.inspection_presentation_key()
            })
        {
            self.invalidate_changed_drawing_dependencies();
            let presentation = self.current_inspection();
            self.inspection_panel_cache = Some((
                self.document_revision,
                self.inspection_presentation_key(),
                presentation,
            ));
        }
        let rendered_revision = self.document_revision;
        let state = self.inspection_panel_cache.as_ref().unwrap().2.clone();
        egui::CollapsingHeader::new("Plan de contrôle et inspection IA")
            .default_open(true)
            .show(ui, |ui| {
                if let Some(plan) = &state.plan {
                    let idle = !matches!(self.inspection_run, crate::inspection_run::InspectionRun::Running(..));
                    let restart = ui.add_enabled(idle, egui::Button::new("Recommencer les aperçus (8 maximum)")).clicked();
                    let resume = self.control_plan_continuation.is_some()
                        && ui.add_enabled(idle, egui::Button::new("Continuer les aperçus (8 maximum)")).clicked();
                    if restart || resume {
                        let args = crate::mcp_server::PreviewControlPlanArgs {
                            capture_id: self.capture_id.clone(), expected_revision: self.document_revision, limit: 8,
                            cursor: if resume { self.control_plan_continuation.as_ref().map(|c| c.token.clone()) } else { None },
                        };
                        self.message = match self.preview_control_plan(args) {
                            Ok(_) => "Résultats disponibles dans Dernière page d’aperçus.".into(),
                            Err(error) => { self.control_plan_continuation = None; error },
                        };
                    }
                    self.control_plan_page_panel(ui);
                    ui.collapsing("Avancement du contrôle", |ui| {
                        for item in crate::inspection_progress::summarize(&state) {
                            ui.label(format!("{} · {} · {} · conformité : {}", item.feature_id, item.label, item.status, item.conformity.label()));
                            if item.next_action.code == "outside_2d" {
                                ui.weak(format!("Hors décompte 2D · {} observation(s) historique(s)", item.historical_observations));
                            } else {
                                ui.weak(format!("{} / {} contours · {} observation(s) historique(s)", item.current_observations, item.expected_count, item.historical_observations));
                            }
                            ui.label(format!("Prochaine étape : {}", item.next_action.instruction));
                            if item.next_action.code == "observe_contours"
                                && plan.characteristics.iter().any(|feature| feature.id == item.feature_id
                                    && matches!(feature.kind, crate::dper_drawing::DrawingDimensionKind::Diameter | crate::dper_drawing::DrawingDimensionKind::Radius))
                                && ui.button(format!("Préparer la prochaine observation · {}", item.feature_id)).clicked() {
                                match self.prepare_guided_observation(item.feature_id.clone(), item.next_action.occurrence_id.clone()) {
                                    Ok(()) => self.message = "Observation préparée dans Observer les contours de la photo.".into(),
                                    Err(error) => self.message = error,
                                }
                            }
                            for reason in item.blockers { ui.weak(reason); }
                        }
                    });
                    ui.label(format!(
                        "{} · {} caractéristiques",
                        plan.source_name,
                        plan.characteristics.len()
                    ));
                    if !plan.warnings.is_empty() {
                        ui.collapsing(format!("Avertissements d’extraction ({})", plan.warnings.len()), |ui| {
                            for warning in &plan.warnings {
                                ui.label(warning);
                            }
                        });
                    }
                    if !plan.raster_shapes.is_empty() {
                        ui.collapsing(format!("Formes à vérifier sur le plan image ({})", plan.raster_shapes.len()), |ui| {
                            for shape in &plan.raster_shapes {
                                let bbox = &shape.bbox;
                                ui.label(format!("{} · page {} · x {}, y {} · {} × {} px",
                                    shape.kind.label(), shape.page, bbox.left, bbox.top, bbox.width, bbox.height));
                            }
                        });
                    }
                    drawing_unit_context_panel(ui, plan.unit_context.as_ref());
                    let structure_notes = crate::drawing_structure::summary_lines(plan, &state.occurrence_assignments);
                    if !structure_notes.is_empty() {
                        ui.collapsing("Répétitions et relations du plan", |ui| {
                            for note in structure_notes { ui.label(note); }
                            for group in crate::drawing_structure::occurrence_observations(&state) {
                                ui.label(format!("{} · {} / {} occurrences avec contour courant vérifié. Conformité du groupe : {} · {}.",
                                    group.feature_id, group.observed_occurrence_ids.len(), group.expected_count,
                                    group.conformity.label(), group.decision_explanation()));
                            }
                            for assignment in &state.occurrence_assignments {
                                let status = if assignment.selected_in_session {
                                    "affectation à vérifier sur le plan"
                                } else {
                                    "affectation suspendue, rechargez les candidats et renouvelez le choix"
                                };
                                ui.label(format!("{} · {status}", assignment.feature_id));
                            }
                        });
                    }
                    ui.label(match state.registration.as_ref() {
                        Some(report) if report.correspondences.is_empty() => "Recalage historique : repères non conservés",
                        Some(_) => "Recalage assisté établi",
                        None => "Repères de recalage à définir dans l'éditeur ou via MCP",
                    });
                    if let Some(registration) = &state.registration {
                        ui.collapsing("Repères et résidus du recalage", |ui| {
                            if registration.correspondences.is_empty() {
                                ui.label("Recalage historique : coordonnées des repères non conservées. Refaites le recalage pour en conserver la trace.");
                            } else {
                                ui.label(format!("{} repères retenus sur {} · RMS {:.3} px · maximum retenu {:.3} px",
                                    registration.inlier_indices.len(), registration.correspondences.len(),
                                    registration.rms_error_px, registration.max_error_px));
                                if let Some(threshold) = registration.threshold_px {
                                    ui.label(format!("Seuil de sélection : {threshold:.3} px"));
                                }
                                ui.label("Plan : repère du dessin. Image et résidus : pixels natifs. L'échelle du recalage ne remplace pas l'étalonnage.");
                                for (index, pair) in registration.correspondences.iter().enumerate() {
                                    let status = if registration.inlier_indices.contains(&index) { "Retenu" } else { "Rejeté" };
                                    let residual = registration.residuals_px.get(index)
                                        .map(|value| format!("{value:.3} px")).unwrap_or_else(|| "inconnu".into());
                                    ui.label(format!("{} · {status} · plan ({:.3}, {:.3}) → image ({:.3}, {:.3}) · résidu {residual}",
                                        index + 1, pair.plan.x, pair.plan.y, pair.image.x, pair.image.y));
                                }
                            }
                        });
                    }
                    for binding in &state.bindings {
                        ui.collapsing(format!("Association · {}", binding.candidate.feature_id), |ui| {
                            ui.label(format!("Page {} · géométrie {}", binding.candidate.page, binding.candidate.geometry_id));
                            ui.label(&binding.justification);
                            ui.label("Le contour du plan localise la recherche. La mesure provient uniquement de la photo.");
                            let mut reviewed = binding.reviewed;
                            if ui.checkbox(&mut reviewed, "Association cote / géométrie vérifiée sur le plan").changed() {
                                if let Err(error) = self.review_native_binding(&binding.candidate.id, reviewed, rendered_revision) {
                                    self.message = error;
                                }
                            }
                        });
                    }
                    for candidate in &plan.characteristics {
                        ui.collapsing(format!("{} · {}", candidate.id, candidate.label), |ui| {
                            ui.label(format!(
                                "Nominal : {:?} {:?} · {:?}",
                                candidate.nominal, candidate.unit, candidate.measurability
                            ));
                            ui.label(&candidate.source.exact_text);
                            if let (Some(page), Some(bounds)) = (candidate.source.page, candidate.source.pdf_bbox) {
                                ui.weak(format!("Source page {page} · ({:.2}, {:.2})–({:.2}, {:.2}) pt · mots {}",
                                    bounds.x_min, bounds.y_min, bounds.x_max, bounds.y_max,
                                    candidate.source.word_ids.join(", ")));
                            }
                            if let (Some(page), Some(bounds)) = (candidate.source.page, &candidate.source.bbox) {
                                ui.weak(format!(
                                    "Page {page} · zone OCR x {}, y {}, {} × {} px sur le rendu {} × {} px",
                                    bounds.left, bounds.top, bounds.width, bounds.height,
                                    bounds.image_width, bounds.image_height,
                                ));
                                if let Some(confidence) = candidate.source.confidence {
                                    ui.weak(format!("Confiance de lecture OCR {:.0} / 100", confidence));
                                }
                            }
                            if let Some(reason) = crate::drawing_structure::suspension_reason(candidate) {
                                ui.label(crate::dper_metrology::reason_label(reason));
                            }
                            use crate::dper_drawing::{DrawingDimensionKind as K, DrawingUnit as U};
                            let mut kind = candidate.kind;
                            let mut unit = candidate.unit;
                            egui::ComboBox::from_id_salt(("inspection_kind", &candidate.id)).selected_text(format!("Type : {kind:?}")).show_ui(ui, |ui| {
                                for (label, value) in [("Distance", K::Linear), ("Diamètre", K::Diameter), ("Rayon", K::Radius), ("Angle", K::Angle), ("Profondeur", K::Depth), ("Filetage", K::Thread), ("Tolérance géométrique", K::Geometric), ("À identifier", K::Unknown)] { ui.selectable_value(&mut kind, value, label); }
                            });
                            egui::ComboBox::from_id_salt(("inspection_unit", &candidate.id)).selected_text(format!("Unité : {unit:?}")).show_ui(ui, |ui| {
                                for (label, value) in [("Inconnue", None), ("mm", Some(U::Millimeter)), ("cm", Some(U::Centimeter)), ("m", Some(U::Meter)), ("pouce", Some(U::Inch)), ("degré", Some(U::Degree))] { ui.selectable_value(&mut unit, value, label); }
                            });
                            if kind != candidate.kind || unit != candidate.unit {
                                if let Err(error) = self.handle_inspection_request(InspectionRequest::ProposeInterpretation(
                                    crate::mcp_server::ProposeInterpretationArgs {
                                        expected_revision: rendered_revision, feature_id: candidate.id.clone(), kind, unit,
                                        source_note: "Correction manuelle du type ou de l'unité dans le panneau du plan de contrôle.".into(),
                                    })) { self.message = error; }
                            }
                            for note in &candidate.interpretation_notes { ui.label(note); }
                            if let Some(evidence) = &candidate.unit_context {
                                ui.label(format!("Origine de l'unité : {}", evidence.origin.label()));
                                if candidate.has_unresolved_unit_context() {
                                    ui.label("Unité à résoudre avant toute comparaison de tolérance.");
                                }
                            }
                            for reason in &candidate.reasons {
                                ui.label(reason);
                            }
                        let mut confirmed = candidate.confirmed;
                        if ui.checkbox(&mut confirmed, "Interprétation du plan vérifiée").changed() {
                            if let Err(error) = self.review_native_feature(&candidate.id, confirmed, rendered_revision) {
                                self.message = error;
                            }
                        }
                        });
                    }
                }
                if let Some(id) = crate::inspection_evidence_ui::grouped_inspection_results(ui, &state, &self.measurements) {
                    self.selected_measurement = Some(id);
                }
            });
    }

    pub(crate) fn paint_inspection_evidence(
        &self,
        painter: &egui::Painter,
        rect: egui::Rect,
        width: f32,
        height: f32,
    ) {
        let Some((revision, source_key, state)) = &self.inspection_panel_cache else {
            return;
        };
        if *revision != self.document_revision || source_key != &self.inspection_presentation_key() {
            return;
        }
        if let Some(record) = state.records.last() {
            if record.capture_id != self.capture_id || record.imported {
                return;
            }
            if record
                .outcome
                .blocking_reasons
                .iter()
                .any(|reason| reason.contains("changed") || reason.contains("stale"))
            {
                return;
            }
            for (points, color) in [
                (
                    &record.result.evidence.accepted_points,
                    egui::Color32::LIGHT_GREEN,
                ),
                (
                    &record.result.evidence.rejected_points,
                    egui::Color32::LIGHT_RED,
                ),
            ] {
                for point in points {
                    painter.circle_filled(
                        Self::point_to_screen(*point, rect, width, height),
                        2.0,
                        color,
                    );
                }
            }
            if let Some(clearance) = &record.clearance {
                let center = Self::point_to_screen(clearance.result.center, rect, width, height);
                let reference_edges = match &clearance.result.reference {
                    crate::dper_clearance::ClearanceReferenceEvidence::ObservedRectangle { edges, .. } => edges.as_slice(),
                    _ => &[],
                };
                for evidence in reference_edges.iter().map(|edge| &edge.evidence)
                    .chain(clearance.result.stops.iter().map(|stop| &stop.evidence)) {
                    for (points, color) in [(&evidence.accepted_points, egui::Color32::LIGHT_GREEN),
                        (&evidence.rejected_points, egui::Color32::LIGHT_RED)] {
                        for point in points {
                            painter.circle_filled(Self::point_to_screen(*point, rect, width, height), 2.0, color);
                        }
                    }
                }
                for stop in &clearance.result.stops {
                    let contact = Self::point_to_screen(stop.closest_point, rect, width, height);
                    painter.line_segment([center, contact], egui::Stroke::new(1.0, egui::Color32::YELLOW));
                    painter.circle_stroke(contact, 5.0, egui::Stroke::new(2.0, egui::Color32::YELLOW));
                }
            }
        }
    }
}

fn drawing_unit_context_panel(ui: &mut egui::Ui, context: Option<&crate::dper_drawing::DrawingUnitContext>) {
    let Some(context) = context else {
        ui.label("Contexte d'unités historique : provenance non conservée. Réanalysez le document pour la retrouver.");
        return;
    };
    ui.label(format!("Unités du document : {}", context.status.label()));
    if context.status == crate::dper_drawing::DrawingUnitStatus::Conflict {
        ui.label("Déclarations contradictoires : aucune unité documentaire n'est héritée. Les unités explicites des cotes sont conservées.");
    }
    ui.collapsing("Sources des déclarations d'unités", |ui| {
        if context.declarations.is_empty() {
            ui.label("Aucune déclaration reconnue ; aucune unité implicite.");
        }
        for (index, declaration) in context.declarations.iter().enumerate() {
            ui.label(format!("{} · page {} · {}", index + 1,
                declaration.page.map(|page| page.to_string()).unwrap_or_else(|| "inconnue".into()),
                declaration.exact_text));
            ui.label(format!("Unités reconnues : {:?}", declaration.units));
            if let Some(bbox) = declaration.pdf_bbox {
                ui.weak(format!("Boîte PDF : ({:.3}, {:.3})–({:.3}, {:.3}) pt", bbox.x_min, bbox.y_min, bbox.x_max, bbox.y_max));
            }
            if !declaration.word_ids.is_empty() {
                ui.weak(format!("Mots sources : {}", declaration.word_ids.join(", ")));
            }
        }
    });
}

#[cfg(test)]
#[path = "inspection_review_tests.rs"]
mod native_review_tests;
