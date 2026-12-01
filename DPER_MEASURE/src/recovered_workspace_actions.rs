//! Original workspace actions recovered from the pre-sync backup.
use super::*;

const ANNOTATION_BADGE_SIZE: Vec2 = Vec2::new(30.0, 20.0);

impl DperMeasureApp {
    pub(super) fn record_display_correction_change(&mut self, before: DisplayCorrection, dragging: bool) {
        let after = self.display_correction;
        if before == after || self.image.is_none() { return; }
        let merged = if self.display_correction_drag_active {
            if let Some(MeasurementHistoryAction::DisplayAdjusted { after: previous_after, .. }) = self.undo_history.last_mut() {
                *previous_after = after;
                true
            } else { false }
        } else { false };
        if !merged { self.undo_history.push(MeasurementHistoryAction::DisplayAdjusted { before, after }); }
        if matches!(self.undo_history.last(), Some(MeasurementHistoryAction::DisplayAdjusted { before, after }) if before == after) {
            self.undo_history.pop();
        }
        self.redo_history.clear();
        self.display_correction_drag_active = dragging;
        self.display_history_priority = true;
    }

    pub(super) fn refresh_changed_display(&mut self, ctx: &egui::Context) {
        if self.display_texture_dirty {
            self.refresh_display_texture(ctx);
            self.assess_current_quality();
            self.display_texture_dirty = false;
        }
    }

    pub(super) fn close_loaded_image(&mut self) {
        if self.image.is_none() {
            self.message = "Aucune image chargée à fermer.".into();
            return;
        }
        if self.capture_timer.is_some() || self.timelapse_capture.is_some() || self.video_recording.is_some()
            || self.export_dialog.is_some()
        {
            self.message = "Terminez la capture, l’enregistrement ou l’export avant de fermer l’image.".into();
            return;
        }
        if !self.session_saved || self.has_unfinished_image_action() {
            self.confirm_close_image = true;
            return;
        }
        self.unload_current_image();
    }

    pub(super) fn has_unfinished_image_action(&self) -> bool {
        !self.pending.is_empty() || self.calibration_mode || self.measurement_gesture_active()
            || self.annotation_mode || !self.annotation_points.is_empty()
    }

    pub(super) fn show_close_image_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm_close_image { return; }
        if self.image.is_none() {
            self.confirm_close_image = false;
            return;
        }
        let unfinished = self.has_unfinished_image_action();
        let mut save = false;
        let mut discard = false;
        let mut cancel = false;
        let response = egui::Modal::new(egui::Id::new("close-image-confirmation"))
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.heading("Fermer l’image ?");
                ui.label("Les modifications de cette image ne sont pas enregistrées.");
                if unfinished {
                    ui.label("Un tracé, un étalonnage ou une annotation est en cours. Vous pouvez revenir le terminer, ou fermer sans enregistrer.");
                }
                ui.label("Le fichier image d’origine restera sur le disque.");
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    save = ui.add_enabled(!unfinished, egui::Button::new("Enregistrer puis fermer…"))
                        .on_disabled_hover_text("Terminez ou annulez le tracé en cours avant d’enregistrer le projet.")
                        .clicked();
                    discard = ui.button(egui::RichText::new("Fermer sans enregistrer")
                        .color(Color32::from_rgb(187, 42, 57))).clicked();
                    let cancel_button = ui.button("Annuler");
                    cancel = cancel_button.clicked();
                });
            });
        if cancel || response.should_close() {
            self.confirm_close_image = false;
        } else if discard {
            self.unload_current_image();
        } else if save && self.save_project_with_result() {
            self.unload_current_image();
        }
    }

    pub(super) fn show_resume_stream_dialog(&mut self, ctx: &egui::Context) {
        let Some((capture_id, revision)) = self.confirm_resume_stream.as_ref() else { return; };
        if capture_id != &self.capture_id || *revision != self.document_revision {
            self.confirm_resume_stream = None;
            self.message = "La capture a changé. Relancez la reprise du flux depuis l’image active.".into();
            return;
        }
        if let Err(error) = self.check_resume_stream() {
            self.confirm_resume_stream = None;
            self.message = error;
            return;
        }
        let response = egui::Modal::new(egui::Id::new("resume-stream-confirmation"))
            .backdrop_color(Color32::from_black_alpha(120))
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .stroke(Stroke::new(1.0, Color32::from_rgb(193, 205, 217)))
                    .corner_radius(9)
                    .shadow(egui::Shadow {
                        offset: [0, 10],
                        blur: 28,
                        spread: 0,
                        color: Color32::from_black_alpha(70),
                    }),
            )
            .show(ctx, |ui| {
                let width = (ctx.content_rect().width() - 32.0).clamp(1.0, 520.0);
                let ink = Color32::from_rgb(24, 38, 54);
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 0.0;

                let close = egui::Frame::new()
                    .fill(Color32::from_rgb(241, 245, 249))
                    .corner_radius(egui::CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 })
                    .inner_margin(egui::Margin::symmetric(16, 7))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("DPER Measure").size(13.0).strong().color(ink));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_sized(
                                    [26.0, 24.0],
                                    egui::Button::new(egui::RichText::new("×").size(19.0).color(ink)),
                                )
                                .on_hover_text("Rester sur l’image")
                                .clicked()
                            }).inner
                        }).inner
                    }).inner;

                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(20, 22))
                    .show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            let (badge, _) = ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
                            ui.painter().rect_filled(badge, 8, Color32::from_rgb(255, 240, 204));
                            ui.painter().text(
                                badge.center(), Align2::CENTER_CENTER, "!",
                                egui::FontId::proportional(22.0), Color32::from_rgb(130, 73, 0),
                            );
                            ui.add_space(8.0);
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new("Reprendre le flux caméra ?")
                                    .size(19.0).strong().color(ink));
                                ui.add_space(7.0);
                                ui.add(egui::Label::new(egui::RichText::new(
                                    "Cette capture contient des modifications non enregistrées. Voulez-vous enregistrer l’image et ses mesures avant de reprendre le flux ?",
                                ).size(14.0).color(Color32::from_rgb(68, 84, 101))).wrap());
                            });
                        });
                    });

                egui::Frame::new()
                    .fill(Color32::from_rgb(241, 245, 249))
                    .corner_radius(egui::CornerRadius { nw: 0, ne: 0, sw: 9, se: 9 })
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true),
                            |ui| {
                                use crate::ui_widgets::{compact_button, Tone};

                                let size = egui::vec2(0.0, 36.0);
                                let cancel = compact_button(ui, "Rester sur l’image", None, Tone::Secondary, size).clicked();
                                let discard = compact_button(ui, "Reprendre sans enregistrer", None, Tone::Danger, size)
                                    .on_hover_text("Les mesures et annotations non enregistrées de cette capture seront perdues.")
                                    .clicked();
                                let save = compact_button(ui, "Enregistrer et reprendre…", None, Tone::Primary, size).clicked();
                                (save, discard, close || cancel)
                            },
                        ).inner
                    }).inner
            });
        let (save, discard, cancel) = response.inner;
        if save || discard || cancel || response.should_close() {
            self.confirm_resume_stream = None;
        }
        let resume = discard || (save && self.save_project_with_result());
        if resume {
            if let Err(error) = self.resume_stream(discard) { self.message = error; }
        }
    }

    pub(super) fn unload_current_image(&mut self) {
        self.part_identity = None;
        self.part_editor = None;
        self.pattern_dialog = None;
        if let Some(document) = self.reference_document.as_mut() {
            for dimension in &mut document.dimensions {
                dimension.measurement_id = None;
            }
        }

        self.image = None;
        self.texture = None;
        self.image_is_imported = false;
        self.active_device = "Aucune image".into();
        self.active_device_id = "no-image".into();
        self.running = false;
        self.paused = true;
        self.camera_task = None;
        self.measurements.clear();
        self.annotations.clear();
        self.measurement_audit_history.clear();
        self.undo_history.clear();
        self.redo_history.clear();
        self.point_edit = None;
        self.display_texture_dirty = false;
        self.display_correction_drag_active = false;
        self.display_history_priority = false;
        self.clear_pending();
        self.set_measurements_selection(Vec::new());
        self.selection_mode = false;
        self.calibration_mode = false;
        self.discard_annotation_draft();
        self.calibration = None;
        self.calibration_history.clear();
        self.mm_per_pixel = None;
        self.expanded_uncertainty_mm.clear();
        self.quality_assessment = None;
        self.right_panel_annotations = false;
        self.zoom = 1.0;
        self.zoom_percent = 100.0;
        self.fit_view = true;
        self.pan = Vec2::ZERO;
        self.capture_id = new_capture_id();
        self.document_revision = self.document_revision.wrapping_add(1);
        // The image session has been saved or explicitly discarded. Its former dirty
        // flag must not block opening another project after the image is closed.
        self.session_saved = true;
        self.confirm_close_image = false;
        self.confirm_resume_stream = None;
        self.message = "Image fermée dans DPER_MEASURE. Le fichier source sur le disque n'a pas été supprimé.".into();
    }

    pub(super) fn add_measurement_with_style(
        &mut self, kind: Tool, points: Vec<Point>, label: Option<String>, capture_id: String,
        calibration_id: Option<String>, mm_per_pixel: Option<f64>, origin: String,
        method: Option<String>, is_construction: bool, drawing_variant: Option<String>,
    ) -> Measurement {
        self.add_measurement_with_style_sources(kind, points, label, capture_id, calibration_id,
            mm_per_pixel, origin, method, is_construction, drawing_variant, Vec::new())
    }

    pub(super) fn add_measurement_with_style_sources(
        &mut self, kind: Tool, points: Vec<Point>, label: Option<String>, capture_id: String,
        calibration_id: Option<String>, mm_per_pixel: Option<f64>, origin: String,
        method: Option<String>, is_construction: bool, drawing_variant: Option<String>,
        source_measurement_ids: Vec<u64>,
    ) -> Measurement {
        let id = self.next_id;
        let expanded_uncertainty_mm = (origin != "vision").then_some(calibration_id.as_deref()).flatten()
            .and_then(|id| self.calibration_history.iter().find(|profile| profile.id == id)
                .and_then(|profile| profile.expanded_uncertainty_mm));
        let calibration_profile = calibration_id.as_deref().and_then(|calibration_id| self.calibration_history.iter()
            .find(|profile| profile.id == calibration_id));
        let mm_per_pixel_x = calibration_profile.and_then(|profile| profile.scale_x_mm_per_pixel).or(mm_per_pixel);
        let mm_per_pixel_y = calibration_profile.and_then(|profile| profile.scale_y_mm_per_pixel).or(mm_per_pixel);
        let protocol_id = self.active_protocol.as_ref().map(|protocol| protocol.id.clone());
        let protocol_version = self.active_protocol.as_ref().map(|protocol| protocol.version);
        let measurement = Measurement {
            id,
            kind,
            is_construction,
            drawing_variant,
            points,
            label: label.unwrap_or_else(|| format!("M{id}")),
            label_position_native_px: None,
            capture_id: capture_id.clone(),
            calibration_id,
            mm_per_pixel,
            mm_per_pixel_x,
            mm_per_pixel_y,
            expanded_uncertainty_mm,
            origin,
            method,
            protocol_id,
            protocol_version,
            source_measurement_ids, dependency_stale: false,
        };
        let exceeds_image = self.image.as_ref().is_some_and(|image| {
            geometry::exceeds_image_bounds(measurement.kind, &measurement.points, image.width, image.height)
        });
        self.next_id += 1;
        let previous_selection = self.selected_measurement;
        let index = self.measurements.len();
        self.measurements.push(measurement.clone());
        self.set_measurement_selection(Some(id));
        self.record_measurement_action(MeasurementHistoryAction::Added {
            measurement: measurement.clone(),
            index,
            previous_selection,
        });
        self.inspection.dependencies.mark_created(id);
        self.refresh_dependency_flags();
        if exceeds_image {
            self.message = "Attention : la géométrie dépasse le bord de l'image source.".into();
        } else {
            self.message = format!("Mesure {} ajoutée à la capture {}", measurement.label, capture_id);
        }
        measurement
    }

    pub(super) fn save_project_with_result(&mut self) -> bool {
        if !self.pending.is_empty() {
            self.message = "Terminez ou annulez le tracé en cours avant d'enregistrer le projet.".into();
            return false;
        }
        let Some(mut project_path) = self.document_file_dialog()
            .set_file_name("inspection.dperproj")
            .add_filter("Projet DPER_MEASURE", &["dperproj"])
            .save_file() else { return false; };
        if project_path.extension().and_then(|ext| ext.to_str())
            .is_none_or(|ext| !ext.eq_ignore_ascii_case("dperproj"))
        {
            project_path.set_extension("dperproj");
        }
        match self.save_project_to_path(&project_path, true) {
            Ok(path) => {
                self.message = format!("Projet enregistré avec sa capture source : {path}");
                true
            }
            Err(error) => {
                self.message = format!("Erreur d'enregistrement du projet : {error}");
                false
            }
        }
    }

    pub(super) fn paint_annotation_draft(&mut self, painter: &egui::Painter, viewport: Rect,
        image_rect: Rect, w: f32, h: f32, hover: Option<Pos2>, focus_editor: bool) {
        let color = annotation_color(self.annotations.len());
        let target = self.annotation_draft_target();
        let anchor = self.annotation_points.first()
            .map(|&point| Self::point_to_screen(point, image_rect, w, h));
        if let Some(point) = anchor {
            Self::paint_vertex(painter, point, color, 5.0);
        }
        if target.is_none() {
            if let Some(pointer) = hover.filter(|point| image_rect.contains(*point)) {
                painter.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                if let Some(first) = anchor {
                    painter.rect_stroke(Rect::from_two_pos(first, pointer), 0.0,
                        Stroke::new(1.5, color), egui::StrokeKind::Inside);
                }
                Self::paint_vertex(painter, pointer, color, 4.0);
            }
            return;
        }

        let (Some(target), Some(anchor)) = (target, anchor) else { return; };
        let ctx = painter.ctx();
        let field_id = egui::Id::new("annotation-inline-text");
        let enter = !focus_editor && ctx.memory(|memory| memory.has_focus(field_id)) && ctx.input_mut(|input|
            input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let width = (viewport.width() - 20.0).clamp(100.0, 280.0);
        let horizontal = if viewport.right() - anchor.x >= width + 26.0 { 14.0 } else { -width - 26.0 };
        let vertical = if viewport.bottom() - anchor.y >= 130.0 { 14.0 } else { -124.0 };
        let mut save = false;
        let mut cancel = false;
        egui::Area::new(egui::Id::new("annotation-inline-editor"))
            .order(egui::Order::Foreground).fixed_pos(anchor + Vec2::new(horizontal, vertical))
            .constrain_to(viewport).movable(false).show(ctx, |ui| {
                *ui.visuals_mut() = dper_visuals();
                egui::Frame::new().fill(Color32::from_rgb(246, 249, 252))
                    .stroke(Stroke::new(1.4, color)).corner_radius(7)
                    .inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                        ui.set_width(width);
                        ui.strong("Commentaire");
                        let edit = ui.add(egui::TextEdit::multiline(&mut self.annotation_text)
                            .id(field_id)
                            .hint_text("Écrire un commentaire…").desired_width(width).desired_rows(2)
                            .return_key(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter)));
                        if focus_editor { edit.request_focus(); }
                        ui.horizontal(|ui| {
                            save = ui.add_enabled(!self.annotation_text.trim().is_empty(), egui::Button::new("Enregistrer")).clicked();
                            cancel = ui.button("Annuler").clicked();
                        });
                    });
            });
        if cancel {
            self.annotation_points.clear();
            self.annotation_text.clear();
            self.message = "Brouillon annulé. Cliquez sur l’image pour placer un autre commentaire.".into();
        } else if enter || save {
            self.add_annotation(target);
        }
    }

    pub(super) fn remove_annotations(&mut self, ids: &[String]) -> bool {
        let before = self.annotations.len();
        self.annotations.retain(|annotation| !ids.contains(&annotation.id));
        let removed = before - self.annotations.len();
        if removed == 0 { return false; }
        self.selected_annotations.retain(|id| !ids.contains(id));
        self.session_saved = false;
        self.document_revision = self.document_revision.wrapping_add(1);
        self.message = format!("{removed} annotation(s) supprimée(s).");
        true
    }

    pub(super) fn delete_selected_annotations(&mut self) -> bool {
        if self.annotation_mode || self.measurement_gesture_active() { return false; }
        let ids = self.selected_annotations.iter().cloned().collect::<Vec<_>>();
        self.remove_annotations(&ids)
    }

    pub(super) fn annotation_target_anchor(&self, annotation: &Annotation) -> Option<Point> {
        match &annotation.target {
            AnnotationTarget::Measurement { measurement_id } => self.measurements.iter()
                .find(|measurement| measurement.id == *measurement_id)
                .and_then(|measurement| {
                    if measurement.points.is_empty() { return None; }
                    let count = measurement.points.len() as f64;
                    Some(Point {
                        x: measurement.points.iter().map(|point| point.x).sum::<f64>() / count,
                        y: measurement.points.iter().map(|point| point.y).sum::<f64>() / count,
                    })
                }),
            AnnotationTarget::Point { point } => Some(*point),
            AnnotationTarget::Zone { first, second } => Some(Point {
                x: (first.x + second.x) * 0.5,
                y: (first.y + second.y) * 0.5,
            }),
        }
    }

    pub(super) fn annotation_visuals(&self, painter: &egui::Painter, image_rect: Rect, w: f32, h: f32)
        -> Vec<AnnotationVisual> {
        let mut occupied = Vec::<Rect>::new();
        for measurement in &self.measurements {
            if let Some(label_rect) = self.measurement_label_card_rect(painter, image_rect, w, h, measurement) {
                occupied.push(label_rect.expand(3.0));
            }
            let source_points = geometry::sampled_curve(measurement.kind, &measurement.points, 96)
                .unwrap_or_else(|| measurement.points.clone());
            let points = source_points.iter()
                .map(|point| Self::point_to_screen(*point, image_rect, w, h))
                .collect::<Vec<_>>();
            for segment in points.windows(2) {
                occupied.push(Rect::from_two_pos(segment[0], segment[1]).expand(5.0));
            }
        }

        let mut visuals = Vec::new();
        for (index, annotation) in self.annotations.iter().enumerate() {
            let anchor = self.annotation_target_anchor(annotation);
            let Some(anchor) = anchor else { continue; };
            let target = Self::point_to_screen(anchor, image_rect, w, h);
            if !image_rect.contains(target) { continue; }

            let manual_position = self.annotation_badge_drag.as_ref()
                .filter(|drag| drag.id == annotation.id && drag.capture_id == self.capture_id)
                .and_then(|drag| drag.preview)
                .or(annotation.badge_position_native_px);
            let badge = manual_position.filter(|point| point.x.is_finite() && point.y.is_finite())
                .map(|point| {
                    let center = Self::annotation_badge_center(Self::point_to_screen(point, image_rect, w, h), image_rect);
                    Rect::from_center_size(center, ANNOTATION_BADGE_SIZE)
                });
            if let Some(rect) = badge {
                occupied.push(rect.expand(3.0));
            }
            visuals.push(AnnotationVisual { id: annotation.id.clone(), index, target, badge });
        }
        for visual in visuals.iter_mut().filter(|visual| visual.badge.is_none()) {
            'rings: for radius in [16.0_f32, 26.0, 38.0, 52.0, 68.0, 88.0] {
                for direction in 0..16 {
                    let angle = direction as f32 * std::f32::consts::TAU / 16.0;
                    let center = visual.target + Vec2::new(angle.cos(), angle.sin()) * radius;
                    let candidate = Rect::from_center_size(center, ANNOTATION_BADGE_SIZE);
                    if candidate.left() < image_rect.left() || candidate.right() > image_rect.right()
                        || candidate.top() < image_rect.top() || candidate.bottom() > image_rect.bottom()
                        || occupied.iter().any(|rect| rect.intersects(candidate))
                    {
                        continue;
                    }
                    visual.badge = Some(candidate);
                    occupied.push(candidate.expand(3.0));
                    break 'rings;
                }
            }

        }
        visuals
    }

    pub(super) fn annotation_badge_center(center: Pos2, image: Rect) -> Pos2 {
        let bounds = image.shrink2(0.5 * ANNOTATION_BADGE_SIZE.min(image.size()));
        center.clamp(bounds.min, bounds.max)
    }

    pub(super) fn annotation_at(&self, pointer: Pos2, rect: Rect, image_w: f32, image_h: f32,
                     painter: &egui::Painter) -> Option<AnnotationVisual> {
        let mut visuals = self.annotation_visuals(painter, rect, image_w, image_h);
        let index = visuals.iter().rposition(|visual| visual.badge.is_some_and(|badge| badge.contains(pointer)))
            .or_else(|| visuals.iter().rposition(|visual| {
                visual.target.distance(pointer)<=10.0
                    || visual.badge.is_some_and(|badge|
                        Self::distance_to_segment(pointer,visual.target,badge.center())<=6.0)
            }))?;
        Some(visuals.swap_remove(index))
    }

    pub(super) fn distance_to_segment(point: Pos2, first: Pos2, second: Pos2) -> f32 {
        let segment=second-first;
        let length_sq=segment.length_sq();
        let along=if length_sq>f32::EPSILON {((point-first).dot(segment)/length_sq).clamp(0.0,1.0)} else {0.0};
        point.distance(first+segment*along)
    }

    pub(super) fn annotation_label_bounds(&self, painter: &egui::Painter, rect: Rect, image_w: f32, image_h: f32)
        -> Vec<(String, [f64; 4])> {
        self.annotation_visuals(painter, rect, image_w, image_h).into_iter().filter_map(|visual| {
            let badge=visual.badge?;
            let a=Self::point_from_screen(badge.min,rect,image_w,image_h);
            let b=Self::point_from_screen(badge.max,rect,image_w,image_h);
            Some((visual.id,[a.x,a.y,b.x,b.y]))
        }).collect()
    }

    pub(super) fn annotation_connector_segments(&self, painter: &egui::Painter, rect: Rect, image_w: f32, image_h: f32)
        -> Vec<(String, Point, Point)> {
        self.annotation_visuals(painter, rect, image_w, image_h).into_iter().filter_map(|visual| {
            let badge=visual.badge?;
            Some((visual.id,Self::point_from_screen(visual.target,rect,image_w,image_h),
                Self::point_from_screen(badge.center(),rect,image_w,image_h)))
        }).collect()
    }

    pub(super) fn choose_measurement_tool(&mut self, tool: Tool) {
        if self.registration_photo_pick_owns_frame() || self.video_recording.is_some()
            || self.timelapse_capture.is_some() {
            self.message = "Terminez la sélection ou l’acquisition avant de choisir un outil.".into();
            return;
        }
        self.cancel_selection_gesture();
        self.pan_mode = false;
        if self.calibration_mode {
            self.message = "Terminez ou annulez l’étalonnage dans la barre de commandes avant de choisir un outil de mesure.".into();
        } else if self.pending.is_empty() {
            self.discard_annotation_draft();
            self.calibration_mode = false;
            self.selection_mode = false;
            self.mode = tool;
            self.drawing_variant = drawing_variants::DrawingVariant::for_tool(tool);
        } else {
            self.message = "Terminez ou annulez le tracé en cours avant de changer d'outil.".into();
        }
    }

    pub(super) fn start_calibration_mode(&mut self) {
        if self.registration_photo_pick_owns_frame() || self.video_recording.is_some()
            || self.timelapse_capture.is_some() {
            self.message = "Terminez la sélection ou l’acquisition avant l’étalonnage.".into();
            return;
        }
        self.pan_mode = false;
        if !self.pending.is_empty() || self.measurement_gesture_active() {
            self.message = "Terminez ou annulez l’action en cours avant l’étalonnage.".into();
            return;
        }
        if self.image.is_none() {
            self.message = "Ouvrez une image ou démarrez un flux avant l’étalonnage.".into();
            return;
        }
        self.freeze_capture();
        self.selection_mode = false;
        self.discard_annotation_draft();
        self.calibration_mode = true;
        self.clear_pending();
        self.message = format!("Étalonnage · {}. {}", self.calibration_type.label(), self.calibration_type.instruction());
    }

    pub(super) fn cancel_calibration_mode(&mut self) {
        self.calibration_mode = false;
        self.clear_pending();
        self.pending_uncertainty_budget = None;
        self.selection_mode = true;
        self.message = "Étalonnage annulé ; mode sélection actif.".into();
    }
}
