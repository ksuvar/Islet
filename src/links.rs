//! Project links (tray menu, Settings > About). They open in the default browser; Islet itself sends nothing.

use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, w};

/// (name, url). Only these can be opened, so the settings page cannot open arbitrary addresses.
const LINKS: [(&str, &str); 3] = [
    ("star", "https://github.com/ksuvar/Islet"),
    ("sponsor", "https://github.com/sponsors/ksuvar"),
    ("coffee", "https://www.buymeacoffee.com/keremsuvar"),
];

fn url(name: &str) -> Option<&'static str> {
    LINKS.iter().find(|l| l.0 == name).map(|l| l.1)
}

/// Opens the link called `name`; false for an unknown name.
pub fn open(name: &str) -> bool {
    let Some(u) = url(name) else { return false };
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(u), None, None, SW_SHOWNORMAL);
    }
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_known_links() {
        assert_eq!(super::url("star"), Some("https://github.com/ksuvar/Islet"));
        assert!(super::url("sponsor").unwrap().starts_with("https://github.com/sponsors/"));
        assert!(super::url("coffee").unwrap().starts_with("https://www.buymeacoffee.com/"));
        assert_eq!(super::url("https://example.com"), None);
        assert_eq!(super::url(""), None);
    }
}
