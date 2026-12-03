//! The installer's strings: English, and Turkish when the Windows display language is Turkish.

use std::sync::OnceLock;

const EN: &[(&str, &str)] = &[
    ("title", "Islet Desktop {v} Setup"),
    ("folder", "Install Islet Desktop to:"),
    ("browse", "..."),
    ("pick", "Choose a folder for Islet Desktop"),
    ("desktop", "Desktop shortcut"),
    ("startup", "Start with Windows"),
    ("webview", "Install Microsoft Edge WebView2 Runtime (Settings need it)"),
    ("options", "Options"),
    ("taskbar", "Use the Islet taskbar (replaces the Windows taskbar)"),
    ("glass", "Use the Glass look"),
    ("glass_unsupported", "Use the Glass look (needs Windows 10 1903 or later)"),
    ("license", "Free software under the <a>GNU GPL v3 or later</a>"),
    ("install", "Install"),
    ("cancel", "Cancel"),
    ("launch", "Launch"),
    ("close", "Close"),
    ("closing", "Closing Islet Desktop…"),
    ("copying", "Installing…"),
    ("getting_webview", "Getting WebView2…"),
    ("done", "Islet Desktop is installed."),
    ("done_no_webview", "Islet Desktop is installed. WebView2 could not be installed, so Settings will not open yet."),
    ("no_payload", "This setup has no app inside. Download it again."),
    ("not_closed", "Islet Desktop did not close. Quit it from the tray icon and try again."),
    ("write_failed", "Could not write to the folder: {e}"),
    ("launch_failed", "Islet Desktop could not start: {e}"),
    ("path.empty", "Choose a folder."),
    ("path.long", "This folder path is too long."),
    ("path.root", "Choose a folder, not a whole drive."),
    ("path.relative", "Use a full path, like C:\\Programs\\Islet."),
    ("path.chars", "The folder name has characters Windows does not allow."),
    ("path.windows", "Islet Desktop cannot be installed inside the Windows folder."),
    ("keep_settings", "Keep your Islet Desktop settings?"),
    ("keep_settings_body", "Choose No to also delete settings, logs and saved data."),
    ("removed", "Islet Desktop was removed."),
    ("uninstall_link", "Remove Islet Desktop from this PC"),
    ("remove_failed", "Some files could not be removed: {e}"),
];

const TR: &[(&str, &str)] = &[
    ("title", "Islet Desktop {v} Kurulumu"),
    ("folder", "Islet Desktop'un kurulacağı klasör:"),
    ("browse", "..."),
    ("pick", "Islet Desktop için bir klasör seçin"),
    ("desktop", "Masaüstü kısayolu"),
    ("startup", "Windows ile başlat"),
    ("webview", "Microsoft Edge WebView2 Runtime'ı kur (Ayarlar için gerekli)"),
    ("options", "Seçenekler"),
    ("taskbar", "Islet görev çubuğunu kullan (Windows'unkinin yerine)"),
    ("glass", "Cam görünümünü kullan"),
    ("glass_unsupported", "Cam görünümünü kullan (Windows 10 1903 veya üstü gerekir)"),
    ("license", "<a>GNU GPL v3 ya da sonrası</a> altında özgür yazılım"),
    ("install", "Kur"),
    ("cancel", "İptal"),
    ("launch", "Başlat"),
    ("close", "Kapat"),
    ("closing", "Islet Desktop kapatılıyor…"),
    ("copying", "Kuruluyor…"),
    ("getting_webview", "WebView2 indiriliyor…"),
    ("done", "Islet Desktop kuruldu."),
    ("done_no_webview", "Islet Desktop kuruldu. WebView2 kurulamadı, bu yüzden Ayarlar şimdilik açılmaz."),
    ("no_payload", "Bu kurulum dosyasında uygulama yok. Lütfen yeniden indirin."),
    ("not_closed", "Islet Desktop kapanmadı. Bildirim alanındaki simgesinden çıkıp yeniden deneyin."),
    ("write_failed", "Klasöre yazılamadı: {e}"),
    ("launch_failed", "Islet Desktop başlatılamadı: {e}"),
    ("path.empty", "Bir klasör seçin."),
    ("path.long", "Bu klasör yolu çok uzun."),
    ("path.root", "Sürücünün tamamını değil, bir klasör seçin."),
    ("path.relative", "Tam bir yol yazın, örneğin C:\\Programlar\\Islet."),
    ("path.chars", "Klasör adında Windows'un izin vermediği karakterler var."),
    ("path.windows", "Islet Desktop, Windows klasörünün içine kurulamaz."),
    ("keep_settings", "Islet Desktop ayarlarınız kalsın mı?"),
    ("keep_settings_body", "Ayarları, günlükleri ve kayıtlı verileri de silmek için Hayır'ı seçin."),
    ("uninstall_link", "Islet Desktop'u bu bilgisayardan kaldır"),
    ("removed", "Islet Desktop kaldırıldı."),
    ("remove_failed", "Bazı dosyalar silinemedi: {e}"),
];

fn turkish() -> bool {
    static TR_UI: OnceLock<bool> = OnceLock::new();
    // LANG_TURKISH = 0x1F (primary language id, low 10 bits).
    *TR_UI.get_or_init(|| unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() } & 0x3FF == 0x1F)
}

pub fn t(key: &str) -> &'static str {
    let find = |table: &[(&str, &'static str)]| table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    (if turkish() { find(TR) } else { None }).or_else(|| find(EN)).unwrap_or("")
}

#[cfg(test)]
mod tests {
    #[test]
    fn tables_match() {
        for (k, _) in super::EN {
            assert!(super::TR.iter().any(|(t, _)| t == k), "tr misses {k}");
        }
        assert_eq!(super::EN.len(), super::TR.len());
        for (_, v) in super::EN.iter().chain(super::TR) {
            assert!(!v.contains('\u{2014}') && !v.contains('\u{2013}'), "no dashes in UI text: {v}");
        }
    }
}
