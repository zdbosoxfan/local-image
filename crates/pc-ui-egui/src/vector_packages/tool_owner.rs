//! Which app tool, persona and module activated a vector canvas tool bridge.

/// Captured when a bridge activates. Each bridge decides what leaving its owner cancels.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ToolOwner {
    tool: crate::state::Tool,
    persona: photocraft_engine::toolsets::Persona,
    module: crate::Module,
}

impl ToolOwner {
    pub(crate) fn capture(app: &crate::PhotocraftApp) -> Self {
        Self { tool: app.ui.tool, persona: app.session.prefs().toolbar.persona, module: app.current_module }
    }

    pub(crate) fn is_current(self, app: &crate::PhotocraftApp) -> bool {
        self == Self::capture(app)
    }
}

#[cfg(test)]
mod tests {
    use crate::state::Tool as AppTool;
    use crate::{Module, PhotocraftApp};
    use photocraft_engine::Session;
    use photocraft_engine::toolsets::Persona;

    type Hook = fn(&PhotocraftApp, &egui::Context);

    /// Activates a bridge under `tool`, then leaves that tool, the Vector persona or the module
    /// in turn: the bridge stays active until the frame after the change.
    fn assert_leaving_deactivates(tool: AppTool, activate: Hook, frame: Hook, active: fn(&egui::Context) -> bool) {
        for cause in 0..3 {
            let mut app = PhotocraftApp::new(Session::new(), Default::default());
            app.session.edit_prefs(|p| p.toolbar.persona = Persona::Vector);
            app.ui.tool = tool;
            let ctx = egui::Context::default();
            activate(&app, &ctx);
            frame(&app, &ctx);
            assert!(active(&ctx), "{tool:?} inactive before cause {cause}");
            match cause {
                0 => app.ui.tool = AppTool::Hand,
                1 => app.session.edit_prefs(|p| p.toolbar.persona = Persona::Pixel),
                _ => app.current_module = Module::Develop,
            }
            frame(&app, &ctx);
            assert!(!active(&ctx), "{tool:?} still active after cause {cause}");
        }
    }

    #[test]
    fn anchor_tools_deactivate_when_the_app_leaves_them() {
        use crate::anchor_tools as a;
        assert_leaving_deactivates(
            AppTool::AddAnchor,
            |app, ctx| a::activate(app, ctx, Some(a::Tool::AddAnchor)),
            a::frame,
            |ctx| a::bridge(ctx).tool.is_some(),
        );
    }

    #[test]
    fn distort_tools_deactivate_when_the_app_leaves_them() {
        use crate::distort_tools as d;
        assert_leaving_deactivates(AppTool::VectorWarp, |app, ctx| d::activate(app, ctx, Some(d::Tool::Warp)), d::frame, |ctx| d::bridge(ctx).tool.is_some());
    }

    #[test]
    fn eyedropper_deactivates_when_the_app_leaves_it() {
        use crate::vector_eyedropper as e;
        assert_leaving_deactivates(
            AppTool::StylePicker,
            |app, ctx| e::activate(app, ctx, Some(e::Tool::StylePicker)),
            e::frame,
            |ctx| e::bridge(ctx).tool.is_some(),
        );
    }

    #[test]
    fn selection_deactivates_when_the_app_leaves_it() {
        use crate::vector_packages::selection as s;
        assert_leaving_deactivates(
            AppTool::VectorLasso,
            |app, ctx| s::activate(app, ctx, s::Tool::Lasso, false, Default::default()),
            s::frame,
            |ctx| s::bridge(ctx).tool.is_some(),
        );
    }

    #[test]
    fn measure_deactivates_when_the_app_leaves_it() {
        use crate::measure as m;
        assert_leaving_deactivates(AppTool::Measure, |app, ctx| m::activate(app, ctx, m::Mode::Measure), m::frame, |ctx| m::bridge(ctx).mode.is_some());
    }
}
