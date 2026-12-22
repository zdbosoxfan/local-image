use crate::LightcraftApp;
use serde_json::Value;

impl LightcraftApp {
    /// Straighten to `angle`. During a drag every step turns the crop the drag started from: turning
    /// the last step's crop would keep it at the smallest size the drag passed through.
    pub(crate) fn straighten(&mut self, angle: f64) -> Result<Value, String> {
        let active = self.session.active();
        let start = self.session.interaction.as_ref().filter(|i| Some(i.photo) == active).map(|i| i.original.crop.geometry);
        let from = start.map(|c| serde_json::json!({"rect": [c.rect.x0, c.rect.y0, c.rect.x1, c.rect.y1], "angle": c.angle}));
        self.run("crop.straighten", serde_json::json!({"angle": angle, "from": from}))
    }

    pub(crate) fn auto_straighten(&mut self, ctx: &egui::Context) {
        match self.run("crop.autoStraighten", serde_json::json!({})) {
            Ok(result) if result.get("changed").and_then(Value::as_bool) == Some(false) => {
                self.toast(ctx, li_i18n::library::t("No horizon or vertical lines to level by"));
            }
            Ok(_) => {}
            Err(error) => self.toast_error(ctx, error),
        }
    }
}
