// Smoke test for the gpui-kit dependency.
// Build: cargo build --example gpui_kit_smoke   (dot-source ..\..\tools\gpui-env.ps1 first)
// Run:   cargo run   --example gpui_kit_smoke
use gpui_kit::component::button::*;
use gpui_kit::*;

struct Hello;

impl Render for Hello {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(Button::new("ok").primary().label("GPUI Kit OK"))
    }
}

fn main() {
    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Hello))
            .detach_and_log_err(cx);
    });
}
