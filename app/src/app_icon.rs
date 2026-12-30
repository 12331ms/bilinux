//! Full-color application identity, independent of the symbolic action icons.

use gtk4::gio;
use std::sync::Once;

pub const NAME: &str = "io.github._12331ms.Bilinux";
pub const RESOURCE_PREFIX: &str = "/io/github/_12331ms/Bilinux/app-icon";

pub fn install(theme: &gtk4::IconTheme) {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        gio::resources_register_include!("app_icon.gresource").expect("bundled app icon resource");
    });
    theme.add_resource_path(RESOURCE_PREFIX);
    gtk4::Window::set_default_icon_name(NAME);
}
