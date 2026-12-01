//! DPER-specific ribbon composition and dispatch to existing application actions.
use super::*;
use crate::ribbon::{Command as C, Group as G};

const DPER_WEBSITE: &str = "https://www.dper-drone.com/";
const DOWNLOAD_URL: Option<&str> = option_env!("DPER_MEASURE_DOWNLOAD_URL");

fn camera_button(ui: &mut egui::Ui, icon: UiIcon, label: &str, enabled: bool, active: bool) -> egui::Response {
    ui_widgets::ribbon_command_button(ui, label, icon, Tone::Secondary, active, enabled, false)
        .on_disabled_hover_text(label)
}

#[derive(Clone, Copy)]
enum Action {
    RefreshCamera, Stream, Autofocus, ApplyCameraMode,
    Freeze, Photo, LumixPhoto, Video, TimeLapse, OpenImage, OpenProject, SearchProjects, AssignPart, Save, CloseImage,
    ChooseSessionDirectory, ChooseDefaultDirectory, UseDefaultDirectory,
    StartCalibration, CalibrationMethod(CalibrationType), CancelCalibration, ValidateCalibration,
    Select, Measure(Tool), Finish, Cancel, Undo, Redo, Delete, AlignLine(bool),
    Draw(drawing_variants::DrawingVariant), Construction(bool), Pattern(patterns::PatternKind),
    ImportPlan, Guided, Compare, Comments, Enhance, Image(AdvancedImageAction),
    Report, Export(DataExportFormat), Server,
    HelpManual, CopyVersion, OpenHelpLink(&'static str),
}

impl DperMeasureApp {
    fn ribbon_groups(&self) -> Vec<G<Action>> {
        use Action::*;
        let image = self.image.is_some();
        let acquisition_idle = self.video_recording.is_none() && self.timelapse_capture.is_none();
        let idle = self.pending.is_empty() && !self.measurement_gesture_active() && !self.calibration_mode && acquisition_idle;
        let editable = image && idle;
        let measure = image && idle;
        let server = self.mcp_server.as_ref().is_some_and(|server|
            matches!(server.status(), mcp_server::ServerStatus::Running));
        match self.active_ribbon_tab {
            RibbonTab::Camera => Vec::new(),
            RibbonTab::Capture => vec![
                G::new("capture-photo", "Image fixe", 2, {
                    let mut commands = vec![
                        C::new("capture.freeze", "Figer", UiIcon::Crosshair, Freeze)
                            .enabled(image && self.running && !self.paused && acquisition_idle),
                        C::new("capture.photo", "Photo PNG…", UiIcon::Camera, Photo)
                            .enabled(image && acquisition_idle && self.capture_timer.is_none()),
                    ];
                    if self.lumix_photo_available() {
                        commands.push(C::new("capture.lumix-photo",
                            if self.pending_lumix_photo.is_some() { "Transfert…" } else { "Photo Lumix…" },
                            UiIcon::Camera, LumixPhoto)
                            .enabled(acquisition_idle && self.capture_timer.is_none()
                                && self.pending_lumix_photo.is_none() && self.pending_camera.is_none()));
                    }
                    commands
                }),
                G::new("capture-sequence", "Vidéo et série", 2, vec![
                    C::new("capture.video", if self.video_recording.is_some() { "Arrêter la vidéo" } else { "Vidéo MP4" },
                        UiIcon::Video, Video).enabled(self.running || self.video_recording.is_some()),
                    C::new("capture.timelapse", if self.timelapse_capture.is_some() { "Arrêter la série" } else { "Time-lapse" },
                        UiIcon::Clock, TimeLapse).enabled(self.running || self.timelapse_capture.is_some()),
                ]),
            ],
            RibbonTab::Files => vec![
                G::new("files-open", "Ouvrir", 2, vec![
                    C::new("files.image", "Image…", UiIcon::Image, OpenImage).enabled(idle),
                    C::new("files.project", "Projet…", UiIcon::Folder, OpenProject).enabled(idle),
                    C::new("files.search", "Rechercher un projet…", UiIcon::ZoomIn, SearchProjects),
                ]),
                G::new("files-project", "Projet", 2, vec![
                    C::new("files.part", "Lot et pièce…", UiIcon::Database, AssignPart).enabled(editable),
                    C::new("files.save", "Enregistrer sous…", UiIcon::Save, Save).enabled(editable),
                    C::new("files.close", "Fermer l’image", UiIcon::Close, CloseImage).enabled(image).destructive(),
                ]),
                G::new("files-folders", "Dossiers", 2, vec![
                    C::new("files.folder.session", "Dossier de session…", UiIcon::Folder, ChooseSessionDirectory),
                    C::new("files.folder.default", "Dossier par défaut…", UiIcon::Settings, ChooseDefaultDirectory),
                    C::new("files.folder.reset", "Utiliser le dossier par défaut", UiIcon::Refresh, UseDefaultDirectory)
                        .enabled(self.session_directory.is_some()),
                ]),
            ],
            RibbonTab::Calibration => {
                if !self.calibration_mode {
                    return vec![G::new("calibration-start", "Étalonnage", 1, vec![
                        C::new("calibration.start", "Étalonner", UiIcon::Crosshair, StartCalibration).enabled(image && idle),
                    ])];
                }
                let methods = [
                    ("calibration.segment", "Segment", UiIcon::Distance, CalibrationType::Segment),
                    ("calibration.circle", "Cercle Ø", UiIcon::Point, CalibrationType::CircleDiameter),
                    ("calibration.rectangle", "Rectangle", UiIcon::Rectangle, CalibrationType::RectangleDiagonal),
                    ("calibration.xy", "Multipoint X/Y", UiIcon::Grid, CalibrationType::MultiPointXY),
                ].into_iter().map(|(id, label, icon, method)|
                    C::new(id, label, icon, CalibrationMethod(method)).selected(self.calibration_type == method)).collect();
                let ready = self.calibration_type.can_save(self.pending.len());
                let label = if ready && self.pending.len() < self.calibration_type.point_count() {
                    "Enregistrer l’étalonnage partiel"
                } else { "Valider" };
                vec![G::new("calibration-methods", "Méthode", 3, methods),
                    G::new("calibration-actions", "Actions", 2, vec![
                        C::new("calibration.validate", label, UiIcon::Check, ValidateCalibration).enabled(ready),
                        C::new("calibration.cancel", "Annuler", UiIcon::Undo, CancelCalibration),
                    ])]
            }
            RibbonTab::Measurements => {
                use drawing_variants::DrawingVariant as V;
                let tools = |items: &[(&'static str, &'static str, UiIcon, Tool)]| -> Vec<C<Action>> { items.iter().map(|&(id, label, icon, tool)|
                    C::new(id, label, icon, Measure(tool)).enabled(measure)
                        .selected(!self.selection_mode && !self.calibration_mode && self.mode == tool)).collect() };
                vec![
                    G::new("drawing-purpose", "Nature du tracé", 2, vec![
                        C::new("drawing.measurement", "Mesure", UiIcon::Ruler, Construction(false)).enabled(measure).selected(!self.construction_mode),
                        C::new("drawing.construction", "Construction", UiIcon::Construction, Construction(true)).enabled(measure).selected(self.construction_mode),
                    ]),
                    G::new("measure-selection", "Sélection", 1, vec![
                        C::new("measure.select", "Sélection", UiIcon::Select, Select).enabled(measure).selected(self.selection_mode),
                        C::new("measure.delete", "Supprimer la sélection", UiIcon::Close, Delete)
                            .enabled(editable && self.selected_measurement.is_some()).destructive().shortcut("Suppr"),
                    ]),
                    G::new("measure-distances", "Lignes et angles", 4, [
                        ("measure.distance", "Ligne", UiIcon::Distance, V::Line, Some("Lignes")),
                        ("measure.polyline", "Ligne brisée", UiIcon::Polyline, V::Standard(Tool::Polyline), Some("Lignes")),
                        ("measure.spline", "Spline", UiIcon::Spline, V::Standard(Tool::Spline), Some("Lignes")),
                        ("measure.angle", "Angle", UiIcon::Angle, V::Standard(Tool::Angle), None),
                        ("measure.midpoint", "Ligne par milieu", UiIcon::Distance, V::MidpointLine, Some("Lignes")),
                        ("measure.pointline", "Point-ligne", UiIcon::Distance, V::Standard(Tool::PointLineDistance), None),
                        ("measure.parallel", "Parallèles", UiIcon::Parallel, V::Standard(Tool::ParallelDistance), None),
                    ].into_iter().map(|(id, label, icon, variant, category)| {
                        let mut command = C::new(id, label, icon, Draw(variant)).enabled(measure)
                            .selected(!self.selection_mode && self.drawing_variant == variant);
                        if let Some(category) = category { command = command.category(category); }
                        command
                    }).collect()),
                    G::new("measure-shapes", "Formes et variantes", 2, [
                        ("measure.circle", "Cercle", UiIcon::Point, V::CircleCenter, "Cercles"),
                        ("measure.rectangle", "Rectangle", UiIcon::Rectangle, V::Rectangle2, "Rectangles"),
                        ("measure.square", "Carré — 2 coins", UiIcon::Rectangle, V::Square2, "Rectangles"),
                        ("measure.circle.diameter", "Cercle — 2 points du diamètre", UiIcon::Point, V::CircleDiameter, "Cercles"),
                        ("measure.circle.three", "Cercle — 3 points", UiIcon::Point, V::Circle3, "Cercles"),
                        ("measure.circle.tangent2", "Cercle — 2 tangentes et rayon", UiIcon::Point, V::Circle2Tangent, "Cercles"),
                        ("measure.circle.tangent3", "Cercle — 3 tangentes", UiIcon::Point, V::Circle3Tangent, "Cercles"),
                        ("measure.circlefit", "Cercle ajusté", UiIcon::Point, V::Standard(Tool::CircleFit), "Cercles"),
                        ("measure.rectangle.three", "Rectangle orienté — 3 points", UiIcon::Rectangle, V::Rectangle3, "Rectangles"),
                        ("measure.rectangle.center", "Rectangle — centre et coin", UiIcon::Rectangle, V::CenterRectangle, "Rectangles"),
                        ("measure.rectangle.rounded", "Rectangle arrondi", UiIcon::Rectangle, V::RoundedRectangle, "Rectangles"),
                        ("measure.arc.three", "Arc — 3 points", UiIcon::Angle, V::Arc3, "Arcs"),
                        ("measure.arc.center", "Arc — centre et extrémités", UiIcon::Angle, V::ArcCenter, "Arcs"),
                        ("measure.arc.tangent", "Arc tangent", UiIcon::Angle, V::ArcTangent, "Arcs"),
                        ("measure.polygon", "Polygone", UiIcon::Shapes, V::Standard(Tool::Polygon), "Polygones"),
                        ("measure.ellipse", "Ellipse", UiIcon::Ellipse, V::Standard(Tool::Ellipse), "Ellipses"),
                    ].into_iter().map(|(id, label, icon, variant, category)|
                        C::new(id, label, icon, Draw(variant)).enabled(measure)
                            .selected(!self.selection_mode && self.drawing_variant == variant).category(category)).collect()),
                    G::new("measure-alignment", "Aligner le trait", 2, vec![
                        C::new("measure.align.horizontal", "Horizontal", UiIcon::Distance, AlignLine(true))
                            .enabled(editable && self.selected_line().is_some() && self.pattern_dialog.is_none()),
                        C::new("measure.align.vertical", "Vertical", UiIcon::Distance, AlignLine(false))
                            .enabled(editable && self.selected_line().is_some() && self.pattern_dialog.is_none()),
                    ]),
                    G::new("measure-data", "Coordonnées et comptage", 1, tools(&[
                        ("measure.coordinate", "Coordonnées", UiIcon::Coordinates, Tool::Coordinate),
                        ("measure.count", "Comptage", UiIcon::Crosshair, Tool::ObjectCount),
                    ])),
                    G::new("measure-patterns", "Patterns", 3, vec![
                        C::new("pattern.mirror", "Miroir", UiIcon::Mirror, Pattern(patterns::PatternKind::Mirror))
                            .enabled(editable && self.selected_measurement.is_some()),
                        C::new("pattern.circular", "Circulaire", UiIcon::CircularPattern, Pattern(patterns::PatternKind::Circular))
                            .enabled(editable && self.selected_measurement.is_some()),
                        C::new("pattern.rectangular", "Rectangulaire", UiIcon::RectangularPattern, Pattern(patterns::PatternKind::Rectangular))
                            .enabled(editable && self.selected_measurement.is_some()),
                    ]),
                    G::new("measure-edit", "Tracé et historique", 2, vec![
                        C::new("measure.undo", "Annuler", UiIcon::Undo, Undo).shortcut("Ctrl+Z")
                            .enabled(!self.pending.is_empty() || !self.undo_history.is_empty()),
                        C::new("measure.redo", "Rétablir", UiIcon::Redo, Redo).shortcut("Ctrl+Y")
                            .enabled(!self.redo_history.is_empty() && !self.measurement_gesture_active()
                                && (idle || (self.display_history_priority && matches!(self.redo_history.last(),
                                    Some(MeasurementHistoryAction::DisplayAdjusted { .. }))))),
                        C::new("measure.finish", "Terminer le tracé", UiIcon::Check, Finish).shortcut("Entrée")
                            .enabled(!self.pending.is_empty() && !self.calibration_mode),
                        C::new("measure.cancel", "Quitter le tracé", UiIcon::Close, Cancel).shortcut("Échap"),
                    ]),
                ]
            }
            RibbonTab::Inspection => vec![
                G::new("inspection-reference", "Référence", 1, vec![
                    C::new("inspection.import", "Importer un plan…", UiIcon::Layers, ImportPlan).enabled(idle),
                ]),
                G::new("inspection-control", "Contrôle", 2, vec![
                    C::new("inspection.guided", "Parcours guidé", UiIcon::Document, Guided),
                    C::new("inspection.compare", "Comparer A/B…", UiIcon::Database, Compare).enabled(editable),
                    C::new("inspection.comments", "Commentaires", UiIcon::Comment, Comments),
                ]),
            ],
            RibbonTab::Image => vec![
                G::new("image-quality", "Qualité", 1, vec![C::new("image.enhance", "Améliorer", UiIcon::Sun, Enhance)
                    .enabled(image && (!self.running || self.paused))]),
                G::new("image-geometry", "Corrections optiques", 1, vec![
                    C::new("image.perspective", "Perspective…", UiIcon::Crop, Image(AdvancedImageAction::RectifyPerspective)).enabled(editable),
                    C::new("image.flatfield", "Flat-field…", UiIcon::Image, Image(AdvancedImageAction::FlatField)).enabled(editable),
                    C::new("image.radial", "Distorsion radiale…", UiIcon::Shapes, Image(AdvancedImageAction::RadialDistortion)).enabled(editable),
                    C::new("image.calibrate", "Mire de distorsion…", UiIcon::Crosshair, Image(AdvancedImageAction::CalibrateDistortion)).enabled(idle),
                ]),
                G::new("image-assembly", "Assemblage", 2, vec![
                    C::new("image.focus", "Empilement focus…", UiIcon::Layers, Image(AdvancedImageAction::FocusStack)).enabled(idle),
                    C::new("image.panorama", "Panorama…", UiIcon::Image, Image(AdvancedImageAction::Panorama)).enabled(idle),
                ]),
            ],
            RibbonTab::Exports => vec![
                G::new("exports-report", "Rapport", 1, vec![C::new("exports.report", "Rapport PDF / PPTX…", UiIcon::Document, Report).enabled(idle)]),
                G::new("exports-data", "Mesures", 2, vec![
                    C::new("exports.csv", "CSV", UiIcon::Grid, Export(DataExportFormat::Csv)).enabled(editable),
                    C::new("exports.xlsx", "Excel", UiIcon::Grid, Export(DataExportFormat::Xlsx)).enabled(editable),
                    C::new("exports.json", "Session JSON", UiIcon::Document, Export(DataExportFormat::SessionJson)).enabled(editable),
                    C::new("exports.profiles", "Profils JSON", UiIcon::Crosshair, Export(DataExportFormat::CalibrationJson)).enabled(editable),
                ]),
                G::new("exports-images", "Images et CAO", 2, vec![
                    C::new("exports.png", "Image annotée", UiIcon::Image, Export(DataExportFormat::AnnotatedPng)).enabled(editable),
                    C::new("exports.dxf", "DXF", UiIcon::Export, Export(DataExportFormat::Dxf)).enabled(editable),
                    C::new("exports.svg", "SVG", UiIcon::Shapes, Export(DataExportFormat::Svg)).enabled(editable),
                    C::new("exports.tiff", "OME-TIFF", UiIcon::Image, Export(DataExportFormat::OmeTiff)).enabled(editable),
                ]),
            ],
            RibbonTab::Automation => vec![G::new("automation-server", "Serveur MCP", 1, vec![
                C::new("automation.server", if server { "Arrêter le serveur" } else { "Démarrer le serveur" }, UiIcon::Database, Server).selected(server),
            ])],
            RibbonTab::Help => {
                let mut commands = vec![
                    C::new("help.manual", "Manuel utilisateur", UiIcon::Document, HelpManual),
                    C::new("help.website", "Site DPER", UiIcon::Help, OpenHelpLink(DPER_WEBSITE)),
                ];
                if let Some(url) = DOWNLOAD_URL.filter(|url| !url.is_empty()) {
                    commands.push(C::new("help.download", "Téléchargement", UiIcon::Export, OpenHelpLink(url)));
                }
                vec![
                    G::new("help-resources", "Ressources", 1, commands),
                    G::new("help-about", "À propos", 1, vec![
                        C::new("help.version", "Copier la version", UiIcon::Document, CopyVersion),
                    ]),
                ]
            }
        }
    }

    pub(super) fn command_ribbon_ui(&mut self, ctx: &egui::Context) -> bool {
        let groups = self.ribbon_groups();
        let mut chosen = None;
        egui::TopBottomPanel::top("command-ribbon")
            .frame(egui::Frame::new().fill(Color32::from_rgb(33, 40, 49))
                .stroke(Stroke::new(1.0, Color32::from_rgb(58, 68, 78)))
                .inner_margin(egui::Margin::symmetric(12, 5)))
            .show(ctx, |ui| {
                if self.registration_photo_pick_owns_frame() || self.numeric_resize_dialog.is_some() { ui.disable(); }
                ui.visuals_mut().override_text_color = Some(Color32::from_rgb(219, 234, 246));
                ui.visuals_mut().extreme_bg_color = Color32::from_rgb(12, 27, 43);
                ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::from_rgb(28, 53, 77);
                ui.visuals_mut().widgets.hovered.weak_bg_fill = Color32::from_rgb(39, 78, 111);
                ui.visuals_mut().widgets.active.weak_bg_fill = Color32::from_rgb(0, 112, 171);
                ui.spacing_mut().item_spacing = egui::vec2(5.0, 4.0);
                if self.active_ribbon_tab == RibbonTab::Camera {
                    chosen = self.camera_console(ui);
                    return;
                }
                if self.active_ribbon_tab == RibbonTab::Calibration && self.calibration_mode {
                    let card_width = if self.calibration_type == CalibrationType::MultiPointXY { 400.0 } else { 240.0 };
                    chosen = crate::ribbon::show_with_inserted_control(ui, &groups, 1, card_width + 7.0, |ui| {
                        ui.add_space(7.0);
                        let width = card_width.min(ui.available_width());
                        self.calibration_reference_card(ui, width);
                    });
                } else { chosen = crate::ribbon::show(ui, &groups); }
                ui.separator();
                self.ribbon_options(ui);
            });
        let changed = chosen.is_some_and(|action| self.execute_ribbon_action(ctx, action));
        self.help_manual_ui(ctx);
        changed
    }

    fn camera_console(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        use Action::*;

        let mut action = None;
        self.ribbon_options(ui);
        ui.add_space(5.0);
        let active = self.running && !self.camera_selection_changed();
        let lumix = active && self.active_device_id.starts_with(camera::LUMIX_USB_ID_PREFIX);
        let android = active && self.active_device_id.starts_with(camera::ANDROID_USB_ID_PREFIX);
        let opening = self.pending_camera.is_some();
        let recording = self.video_recording.is_some();
        let idle = !recording && self.timelapse_capture.is_none() && self.capture_timer.is_none()
            && self.pending_lumix_photo.is_none() && self.pending_autofocus.is_none();
        let ready = active && !opening && self.image.is_some();
        let has_device = self.cameras.get(self.selected_camera).is_some();
        let muted = Color32::from_rgb(159, 182, 202);

        egui::Frame::new().fill(Color32::from_rgb(20, 32, 46))
            .stroke(Stroke::new(1.0, Color32::from_rgb(50, 68, 86)))
            .corner_radius(9).inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let (state, color) = if recording {
                        ("Enregistrement", Color32::from_rgb(255, 133, 145))
                    } else if opening {
                        ("Connexion…", muted)
                    } else if !active {
                        ("Flux arrêté", muted)
                    } else if self.paused {
                        ("Image figée", muted)
                    } else {
                        ("En direct", Color32::from_rgb(89, 227, 172))
                    };
                    ui.label(egui::RichText::new(state).strong().color(color));
                    if let Some(image) = self.image.as_ref().filter(|_| active) {
                        ui.label(egui::RichText::new(format!("{} × {}", image.width, image.height)).color(muted));
                    }
                    ui.separator();
                    if camera_button(ui, UiIcon::Refresh, "Actualiser", !opening, false)
                        .on_hover_text("Actualiser les périphériques").clicked()
                    {
                        action = Some(RefreshCamera);
                    }
                    let stream_label = if !active { "Démarrer" } else if self.paused { "Reprendre" } else { "Figer" };
                    let stream_icon = if active && !self.paused { UiIcon::Crosshair } else { UiIcon::Play };
                    if camera_button(ui, stream_icon, stream_label, has_device && idle && !opening, !active).clicked() {
                        action = Some(Stream);
                    }
                    ui.separator();
                    if camera_button(ui, UiIcon::Image, "Mode photo", !recording, !self.camera_video_mode).clicked() {
                        self.camera_video_mode = false;
                    }
                    if camera_button(ui, UiIcon::Video, "Mode vidéo",
                        !recording, self.camera_video_mode || recording)
                        .on_hover_text("Enregistrer le flux sur ce PC").clicked()
                    {
                        self.camera_video_mode = true;
                    }
                    ui.separator();
                    if self.camera_video_mode || recording {
                        let label = if recording { "Arrêter" } else { "Vidéo MP4" };
                        let icon = if recording { UiIcon::Close } else { UiIcon::Video };
                        let help = if recording { "Arrêter l’enregistrement" } else { "Enregistrer l’aperçu en MP4 sur le PC" };
                        if camera_button(ui, icon, label, recording || (ready && idle && !self.paused), recording)
                            .on_hover_text(help).clicked()
                        {
                            action = Some(Video);
                        }
                    } else {
                        let label = if self.pending_lumix_photo.is_some() && lumix { "Transfert…" }
                            else if lumix { "Photo originale…" } else { "Photo PNG…" };
                        let help = if lumix { "Déclencher le Lumix et transférer le JPEG original" } else { "Capturer une photo PNG" };
                        if camera_button(ui, UiIcon::Camera, label, ready && idle, false)
                            .on_hover_text(help).clicked()
                        {
                            action = Some(if lumix { LumixPhoto } else { Photo });
                        }
                    }
                    if lumix {
                        if camera_button(ui, UiIcon::Crosshair, "Autofocus",
                            ready && idle && !self.paused, self.pending_autofocus.is_some())
                            .on_hover_text("Déclencher la mise au point du Lumix").clicked()
                        {
                            action = Some(Autofocus);
                        }
                        if let Some(status) = &self.autofocus_status {
                            ui.label(egui::RichText::new(status.as_str()).small().color(muted));
                        }
                    } else if android {
                        let enabled = ready && idle && !self.paused && self.session_saved
                            && !self.has_unfinished_image_action() && !self.mcp_mutation_blocked();
                        let mut step = self.android_zoom_step;
                        let response = ui.add_enabled(enabled,
                            egui::Slider::new(&mut step, 0..=android_usb::MAX_ZOOM_STEP)
                                .text("Zoom caméra")
                                .custom_formatter(|value, _| format!("×{:.2}", android_usb::zoom_factor(value.round() as u8)))
                                .clamping(egui::SliderClamping::Always))
                            .on_hover_text("Grossissement demandé au téléphone. Android applique la plage de son objectif.")
                            .on_disabled_hover_text("Reprenez le direct ou terminez l’acquisition en cours.");
                        if response.changed() {
                            if let Err(error) = self.set_android_camera_zoom(step) { self.message = error; }
                        }
                        ui.label(egui::RichText::new("Mise au point gérée par Android").small().color(muted))
                            .on_hover_text("Le flux USB scrcpy ne fournit pas de déclenchement autofocus à distance.");
                    }
                    if !self.camera_modes.is_empty() {
                        ui.separator();
                        if self.camera_format_buttons(ui, has_device && idle && !opening) {
                            action = Some(ApplyCameraMode);
                        }
                    }
                });
                if active && !self.camera_controls.is_empty()
                    && self.camera_controls_camera.as_deref() == Some(self.active_device_id.as_str())
                {
                    egui::CollapsingHeader::new("Contrôles du périphérique")
                        .show(ui, |ui| self.driver_camera_controls(ui, idle && !opening));
                }
            });
        action
    }

    fn camera_format_buttons(&mut self, ui: &mut egui::Ui, enabled: bool) -> bool {
        let old = self.selected_camera_mode;
        let current = old.and_then(|index| self.camera_modes.get(index)).or_else(|| {
            let image = self.image.as_ref()?;
            self.camera_modes.iter().find(|mode| {
                (mode.format.width(), mode.format.height(), mode.format.frame_rate())
                    == (image.width, image.height, self.camera_frame_rate)
            })
        }).unwrap_or(&self.camera_modes[0]).format;
        let size = (current.width(), current.height());

        let resolution = camera_button(ui, UiIcon::Fit, "Résolution", enabled, false)
            .on_hover_text("Résolutions proposées par le pilote");
        raised_menu_popup(&resolution, |ui| {
            *ui.visuals_mut() = dper_visuals();
            ui.label("Résolution");
            ui.selectable_value(&mut self.selected_camera_mode, None, "Automatique");
            let mut resolutions = BTreeSet::new();
            for (index, mode) in self.camera_modes.iter().enumerate() {
                let dimensions = (mode.format.width(), mode.format.height());
                if resolutions.insert(dimensions) {
                    let matching_rate = self.camera_modes.iter().position(|candidate| {
                        (candidate.format.width(), candidate.format.height()) == dimensions
                            && candidate.format.frame_rate() == current.frame_rate()
                    });
                    let label = format!("{} × {}", dimensions.0, dimensions.1);
                    if ui.selectable_label(old.is_some() && size == dimensions, label).clicked() {
                        self.selected_camera_mode = Some(matching_rate.unwrap_or(index));
                    }
                }
            }
        });

        let cadence = camera_button(ui, UiIcon::Clock, "Cadence FPS", enabled, false)
            .on_hover_text("Cadence FPS et format vidéo");
        raised_menu_popup(&cadence, |ui| {
            *ui.visuals_mut() = dper_visuals();
            ui.label(format!("Cadence · {} × {}", size.0, size.1));
            for (index, mode) in self.camera_modes.iter().enumerate() {
                if (mode.format.width(), mode.format.height()) == size
                    && ui.selectable_label(old == Some(index), &mode.label).clicked()
                {
                    self.selected_camera_mode = Some(index);
                }
            }
        });
        old != self.selected_camera_mode
    }

    fn execute_ribbon_action(&mut self, ctx: &egui::Context, action: Action) -> bool {
        use Action::*;
        match action {
            RefreshCamera => self.refresh_cameras(),
            Stream => if self.video_recording.is_some() || self.timelapse_capture.is_some() {
                self.message = "Arrêtez l’acquisition avant de modifier le flux.".into();
            } else if self.running && !self.camera_selection_changed() { self.toggle_stream_pause(); } else { self.start_camera(); },
            Autofocus => self.request_lumix_autofocus(ctx),
            ApplyCameraMode => self.start_camera(),
            Freeze => self.freeze_capture(),
            Photo => self.capture_photo(),
            LumixPhoto => self.capture_lumix_photo(),
            Video => if self.video_recording.is_some() {
                self.message = self.stop_video_recording("terminé").unwrap_or_else(|| "Enregistrement MP4 arrêté.".into());
            } else { self.start_video_recording(); },
            TimeLapse => if self.timelapse_capture.is_some() {
                self.message = self.stop_time_lapse("interrompu", true).unwrap_or_else(|| "Time-lapse arrêté.".into());
            } else { self.start_time_lapse(); },
            OpenImage => self.open_image(ctx), OpenProject => self.open_project(ctx),
            SearchProjects => self.start_project_search(), AssignPart => self.start_part_editor(),
            Save => self.save_project(), CloseImage => self.close_loaded_image(),
            ChooseSessionDirectory => self.choose_session_directory(),
            ChooseDefaultDirectory => self.choose_default_document_directory(),
            UseDefaultDirectory => {
                self.session_directory = None;
                self.message = format!("Dossier de session : {}", self.session_directory().display());
            }
            StartCalibration => self.start_calibration_mode(),
            CalibrationMethod(method) => if self.calibration_type != method { self.calibration_type = method; self.clear_pending(); },
            CancelCalibration => self.cancel_calibration_mode(), ValidateCalibration => self.apply_calibration(),
            Select => {
                self.discard_annotation_draft();
                self.freeze_capture();
                self.selection_mode = true;
                self.pan_mode = false;
            },
            Measure(tool) => { self.choose_measurement_tool(tool); self.right_panel_annotations = false; },
            AlignLine(horizontal) => self.align_selected_line(horizontal),
            Draw(variant) => self.choose_drawing_variant(variant),
            Construction(enabled) => self.set_construction_mode(enabled),
            Pattern(kind) => self.open_pattern(kind),
            Finish => self.finish_measurement(), Cancel => self.escape_active_mode(),
            Undo => self.undo_current_action(), Redo => self.redo_current_action(),
            Delete => { self.delete_selected_measurement(); },
            ImportPlan => { self.right_panel_annotations = false; self.workflow_open_reference_panel = true; self.open_reference_document(); },
            Guided => self.show_guided_examples = true, Compare => self.compare_with_session(),
            Comments => self.right_panel_annotations = true,
            Enhance => {
                match self.image.as_ref().map(|image| quality::automatic_display_correction(&image.rgb)) {
                    Some(Ok(correction)) if correction != self.display_correction => {
                        self.display_correction = correction;
                        self.message = "Amélioration appliquée à l’aperçu ; l’image source reste inchangée.".into();
                        return true;
                    }
                    Some(Ok(_)) => self.message = "L’aperçu est déjà proche du réglage automatique.".into(),
                    Some(Err(error)) => self.message = format!("Amélioration automatique impossible : {error}."),
                    None => self.message = "Ouvrez une image avant l’amélioration automatique.".into(),
                }
            }
            Image(action) => match action {
                AdvancedImageAction::CalibrateDistortion => self.calibrate_optical_distortion(),
                AdvancedImageAction::FlatField => self.apply_flat_field(ctx),
                AdvancedImageAction::RadialDistortion => self.apply_optical_distortion_correction(ctx),
                AdvancedImageAction::FocusStack => self.create_focus_stack(ctx),
                AdvancedImageAction::Panorama => self.start_assisted_panorama(),
                AdvancedImageAction::RectifyPerspective => self.start_rectification(ctx),
            },
            Report => self.open_folder_export(ctx), Export(format) => self.export_current_data(format),
            HelpManual => self.show_help_manual = true,
            CopyVersion => {
                ctx.copy_text(format!("DPER_Measure {}", env!("CARGO_PKG_VERSION")));
                self.message = "Version copiée.".into();
            }
            OpenHelpLink(url) => {
                if let Err(error) = webbrowser::open(url) {
                    self.message = format!("Impossible d’ouvrir le navigateur ({error}). Adresse : {url}");
                    ctx.copy_text(url.to_owned());
                }
            }
            Server => {
                let running = self.mcp_server.as_ref().is_some_and(|server| matches!(server.status(), mcp_server::ServerStatus::Running));
                self.mcp_server = None;
                if running { self.message = "Serveur MCP local arrêté.".into(); }
                else { match mcp_server::start(self.mcp_bridge.clone()) {
                    Ok(server) => { self.mcp_server = Some(server); self.message = format!("Serveur MCP local : {}", mcp_server::MCP_ENDPOINT); }
                    Err(error) => self.message = error,
                } }
            }
        }
        false
    }

    fn ribbon_options(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            match self.active_ribbon_tab {
            RibbonTab::Camera => {
                use camera::SourceKind;

                let previous_kind = self.camera_source_kind;
                ui.label("Type de source");
                egui::ComboBox::from_id_salt("ribbon-camera-source-kind")
                    .selected_text(previous_kind.map_or("Toutes les sources", SourceKind::label))
                    .width(138.0)
                    .show_ui(ui, |ui| {
                        *ui.visuals_mut() = dper_visuals();
                        ui.selectable_value(&mut self.camera_source_kind, None, "Toutes les sources");
                        for kind in SourceKind::OPTIONS {
                            ui.selectable_value(&mut self.camera_source_kind, Some(kind), kind.label())
                                .on_hover_text(kind.connection_help());
                        }
                    });

                if previous_kind != self.camera_source_kind {
                    self.refresh_cameras();
                }
                let visible: Vec<_> = self.cameras.iter().enumerate()
                    .filter_map(|(index, (_, name, id))| self.camera_matches_source_kind(name, id).then_some(index))
                    .collect();
                ui.label("Périphérique");
                let name = self.cameras.get(self.selected_camera)
                    .map(|(_, name, _)| name.as_str()).unwrap_or(if visible.is_empty() {
                        "Aucun périphérique détecté"
                    } else {
                        "Choisir un périphérique"
                    });
                egui::ComboBox::from_id_salt("ribbon-camera-select").selected_text(name).width(190.0).show_ui(ui, |ui| {
                    *ui.visuals_mut() = dper_visuals();
                    for &index in &visible {
                        let (_, name, id) = &self.cameras[index];
                        let homonym = self.cameras.iter().filter(|(_, other, _)| other == name).count() > 1;
                        let label = if homonym { format!("{name} · {id}") } else { name.clone() };
                        ui.selectable_value(&mut self.selected_camera, index, label).on_hover_text(id.as_str());
                    }
                    if visible.is_empty() {
                        ui.label("Branchez le périphérique et cliquez sur Actualiser.");
                    }
                });
                if let Some(kind) = self.camera_source_kind {
                    ui.label("Aide connexion").on_hover_text(kind.connection_help());
                }
                if self.cameras.get(self.selected_camera).is_some_and(|(_, _, id)|
                    self.camera_modes_camera.as_deref() != Some(id.as_str())) {
                    self.camera_modes.clear();
                    self.camera_modes_camera = None;
                    self.selected_camera_mode = None;
                }
                ui.label("Optique");
                let optics_editable = !self.imported_optics_recorded();
                if ui.add_enabled(optics_editable, egui::TextEdit::singleline(&mut self.optical_setup)
                    .desired_width(190.0).hint_text("objectif / distance / zoom")).changed() {
                    self.activate_saved_calibration();
                }
            }
            RibbonTab::Capture => {
                ui.label("Retardateur");
                egui::ComboBox::from_id_salt("ribbon-capture-delay").selected_text(format!("{} s", self.capture_delay_seconds))
                    .show_ui(ui, |ui| { *ui.visuals_mut() = dper_visuals(); for seconds in [0, 3, 5, 10] { ui.selectable_value(&mut self.capture_delay_seconds, seconds, format!("{seconds} s")); } });
                ui.label("Série");
                ui.add_enabled_ui(self.timelapse_capture.is_none(), |ui| {
                    egui::ComboBox::from_id_salt("ribbon-timelapse-interval").selected_text(format!("{} s", self.timelapse_interval_seconds))
                        .show_ui(ui, |ui| { *ui.visuals_mut() = dper_visuals(); for seconds in [1_u16, 2, 5, 10, 30, 60, 300] {
                            ui.selectable_value(&mut self.timelapse_interval_seconds, seconds, format!("{seconds} s"));
                        } });
                    ui.add(egui::DragValue::new(&mut self.timelapse_frame_count).range(2..=500).suffix(" images"));
                });
            }
            RibbonTab::Files => {
                ui.label(format!("Session  {}", self.session_directory().display()));
                ui.separator();
                ui.label(format!("Par défaut  {}", self.default_document_directory().display()));
            }
            RibbonTab::Calibration if self.calibration_mode => {
                ui.label(egui::RichText::new(self.calibration_type.instruction()).size(13.0));
                if self.pending.len() == self.calibration_type.point_count() {
                    ui.separator();
                    ui.label(egui::RichText::new("Glissez un point de référence pour ajuster la mesure.")
                        .size(12.0).color(Color32::from_rgb(133, 211, 232)));
                }
            }
            RibbonTab::Calibration => {
                ui.label("Ouvrez une image ou figez le flux, puis choisissez Étalonner.");
                if self.image_is_imported && ui.button("Appliquer le profil compatible").clicked() {
                    if let Err(error) = self.apply_saved_calibration_to_import() {
                        self.message = error;
                    }
                }
                let multipoint = self.calibration.as_ref()
                    .filter(|profile| profile.reference_type == crate::multipoint_calibration::PROFILE_TYPE)
                    .or_else(|| self.calibration_history.iter().rev()
                        .find(|profile| profile.reference_type == crate::multipoint_calibration::PROFILE_TYPE));
                if let Some(profile) = multipoint {
                    let button = ui.button("Vérification multipoint");
                    egui::Popup::menu(&button).show(|ui| {
                        ui.label(profile.verification_status_label());
                        ui.label(format!("{} · {} / 11 contrôles", profile.id, profile.multipoint_checks.len()));
                        ui.label(format!("Opérateur : {} · {}", profile.author,
                            crate::report::utc_timestamp_at(profile.created_at_unix_secs)));
                        ui.label(format!("Image de référence : {}", profile.reference_image));
                        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                            for check in &profile.multipoint_checks { ui.label(check.label()); }
                            if !profile.corner_verification_residuals_mm.is_empty() {
                                ui.label(format!("Écarts historiques aux quatre coins (mm) : {:?}", profile.corner_verification_residuals_mm));
                            }
                        });
                    });
                }
            }
            RibbonTab::Measurements => { ui.label("Choisissez un outil dans le ruban pour commencer un tracé."); }
            RibbonTab::Help => {
                ui.label(egui::RichText::new(concat!("DPER_Measure v", env!("CARGO_PKG_VERSION"))).strong().color(Color32::from_rgb(218, 230, 239)));
            }
            RibbonTab::Automation => {
                if let Some(server) = &self.mcp_server {
                    match server.status() {
                        mcp_server::ServerStatus::Running => { ui.label(mcp_server::MCP_ENDPOINT); }
                        mcp_server::ServerStatus::Starting => { ui.label("Serveur en cours de démarrage…"); }
                        mcp_server::ServerStatus::Failed(error) => { ui.colored_label(Color32::LIGHT_RED, error); }
                        mcp_server::ServerStatus::Stopped => { ui.label("Serveur arrêté"); }
                    }
                } else { ui.label("Serveur MCP arrêté"); }
            }
            _ => { ui.label("Ouvrez le menu d’un groupe pour afficher toutes ses commandes."); }
            }
        });
    }

    fn help_manual_ui(&mut self, ctx: &egui::Context) {
        if !self.show_help_manual {
            return;
        }
        egui::Window::new("Manuel utilisateur")
            .open(&mut self.show_help_manual)
            .default_width(560.0)
            .default_height(450.0)
            .vscroll(true)
            .show(ctx, |ui| {
                for (title, instructions) in [
                    ("Acquérir une image", "Dans Caméra, sélectionnez le microscope puis démarrez le flux. Utilisez Capture → Figer pour arrêter l’image à l’écran, puis Photo PNG… pour l’enregistrer. Sur le flux direct, Photo PNG… enregistre la trame sans mettre la caméra en pause. Pour une image ou un projet existant, utilisez Fichiers."),
                    ("Étalonner l’image", "Dans Calibration, placez les points sur une longueur connue et saisissez sa valeur. Utilisez un profil établi avec le même réglage optique et la même résolution. Sans étalonnage, les mesures sont affichées en pixels."),
                    ("Mesurer", "Dans Mesures, choisissez un outil et placez les points sur l’image figée. Par exemple, Ligne utilise deux extrémités. Les résultats s’affichent dans le panneau Mesures."),
                    ("Contrôler une cote", "Dans Inspection, importez le plan PDF ou l’image de référence. Vérifiez le nominal, la tolérance et l’association de la cote à la mesure avant de conclure."),
                    ("Enregistrer ou exporter", "Utilisez Fichiers pour enregistrer le projet. Dans Exports, choisissez Rapport PDF / PPTX et sélectionnez les images et mesures à inclure."),
                    ("Résoudre un problème", "Caméra absente : vérifiez la connexion USB, puis cliquez sur Actualiser. Import PDF indisponible : vérifiez Poppler. La reconnaissance de texte sur les scans utilise Tesseract. La vidéo MP4 utilise FFmpeg. Redémarrez DPER_Measure après l’installation d’un prérequis."),
                ] {
                    ui.heading(title);
                    ui.add(egui::Label::new(instructions).wrap());
                    ui.add_space(10.0);
                }
            });
    }

    pub(super) fn manual_tool_options(&mut self, ui: &mut egui::Ui) {
        if self.selection_mode {
            ui.label(egui::RichText::new("Sélection").strong().size(14.0));
            ui.label("Cliquez ou encadrez les tracés.")
                .on_hover_text("Maj : ajouter à la sélection. Ctrl : basculer. Les annotations peuvent aussi être sélectionnées.");
            return;
        }
        let color = if self.construction_mode { Color32::from_rgb(213, 160, 255) } else { Color32::from_rgb(40, 213, 236) };
        ui.label(egui::RichText::new(format!("{} · {}", if self.construction_mode { "Construction" } else { "Mesure" },
            self.drawing_variant.label())).strong().size(14.0).color(color))
            .on_hover_text(self.drawing_variant.instruction());
        ui.separator();
        if matches!(self.drawing_variant, drawing_variants::DrawingVariant::RoundedRectangle | drawing_variants::DrawingVariant::Circle2Tangent) {
            ui.label("Rayon");
            ui.add(egui::DragValue::new(&mut self.drawing_radius_px).range(0.1..=100000.0).speed(0.5).suffix(" px"));
        }
        let snap_available = self.mode != Tool::ObjectCount;
        ui.add_enabled(snap_available, egui::Checkbox::new(&mut self.edge_snap_enabled, "Bords"))
            .on_hover_text("Propose un bord local net et isolé. Décochez Bords pour pointer manuellement.");
        if self.edge_snap_enabled && self.mode != Tool::ObjectCount {
            ui.add_enabled(self.pending.is_empty(), egui::DragValue::new(&mut self.edge_snap_radius).range(2..=24).suffix(" px"))
                .on_hover_text("Rayon de recherche du bord, en pixels natifs.");
        }
        ui.checkbox(&mut self.construction_snap_enabled, "Constructions")
            .on_hover_text("Accrocher aux sommets, centres et intersections des constructions.");
        let expected = self.drawing_variant.required_points().map(|count| count.to_string()).unwrap_or_else(|| match self.mode {
            Tool::Polyline | Tool::Spline => "≥ 2".into(), Tool::ObjectCount => "≥ 1".into(), _ => "≥ 3".into(),
        });
        ui.label(egui::RichText::new(format!("{} / {} points", self.pending.len(), expected)).strong());
        if self.drawing_variant.required_points().is_none_or(|required| self.pending.len() >= required)
            && ui.add_enabled(!self.pending.is_empty(), egui::Button::new("Terminer")).clicked() {
            self.finish_measurement();
        }
        if !self.pending.is_empty() && ui.button("Annuler le tracé").clicked() {
            self.clear_pending();
            self.message = "Tracé en cours annulé.".into();
        }
    }

    fn calibration_reference_card(&mut self, ui: &mut egui::Ui, width: f32) {
        egui::Frame::new().fill(Color32::from_rgb(230, 246, 255))
            .stroke(Stroke::new(1.5, Color32::from_rgb(0, 165, 214)))
            .corner_radius(10).inner_margin(12).show(ui, |ui| {
                *ui.visuals_mut() = dper_visuals();
                ui.set_width((width - 27.0).max(100.0));
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                let required = self.calibration_type.point_count();
                let ready = self.pending.len() == required;
                let points_color = if ready { Color32::from_rgb(23, 124, 73) } else { Color32::from_rgb(45, 87, 124) };
                ui.vertical(|ui| {
                    ui.label("Placez un étalon de longueur connue dans le plan de la surface mesurée. Saisissez sa longueur, indépendante de la cote du plan.");
                    if self.calibration_type == CalibrationType::MultiPointXY {
                        ui.label(egui::RichText::new("Références d’étalonnage").strong().size(17.0)
                                .color(Color32::from_rgb(0, 72, 120)));
                        ui.horizontal_wrapped(|ui| {
                            for (label, value) in [("Étalon X (mm)", &mut self.reference_mm), ("Étalon Y (mm)", &mut self.reference_mm_y),
                                ("Longueur de contrôle X/Y (mm)", &mut self.verification_reference_mm),
                                ("Angle connu (°)", &mut self.verification_reference_angle),
                                ("Écart maximal d’angle (°)", &mut self.verification_angle_tolerance)] {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.label(egui::RichText::new(label).strong().size(12.5));
                                    ui.add(egui::TextEdit::singleline(value).desired_width(90.0)
                                        .font(FontId::proportional(22.0)).margin(egui::vec2(8.0, 5.0)));
                                });
                            }
                        });
                        ui.label(crate::multipoint_calibration::next_step(self.pending.len()));
                        if ui.add_enabled(!self.pending.is_empty(), egui::Button::new("Retirer le dernier point")).clicked() {
                            self.pending.pop();
                        }
                        ui.label(egui::RichText::new(format!("Points : {} / {}", self.pending.len(), required))
                            .strong().color(points_color))
                            .on_hover_text(if ready { "Prêt à valider" } else { "Placez les références sur l’image" });
                    } else {
                        ui.label(egui::RichText::new(self.calibration_type.reference_label()).strong().size(15.0)
                            .color(Color32::from_rgb(0, 72, 120)));
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut self.reference_mm).desired_width(90.0)
                                .font(FontId::proportional(22.0)).margin(egui::vec2(8.0, 5.0)));
                            ui.label(egui::RichText::new("mm").strong().size(14.0));
                        });
                        ui.label(egui::RichText::new(format!("Points : {} / {}", self.pending.len(), required))
                            .strong().color(points_color))
                            .on_hover_text(if ready { "Prêt à valider" } else { "Placez les références sur l’image" });
                    }
                });
            });
    }
}
