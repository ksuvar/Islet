//! Runs the styler's `InitializeXamlDiagnosticsEx` call in a short-lived `islet.exe --xaml-attach` child, so
//! Windows.UI.Xaml.dll and its dependencies never load into the long-running process (their private memory
//! and any threads they start would stay for the whole session). The handles in `init` are already
//! duplicated into the shell host, so the child needs nothing else from us.

use std::path::Path;
use windows::Win32::Foundation::E_FAIL;
use windows::core::HRESULT;

const ARG: &str = "--xaml-attach";

/// Called on the styler's attach thread: starts the child and waits for its result (the HRESULT is its exit
/// code). When the child cannot start, attaches from this process as before.
pub fn run(pid: u32, dll: &Path, init: &str) -> HRESULT {
    let status = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(ARG).arg(pid.to_string()).arg(dll).arg(init).status());
    match status {
        Ok(st) => st.code().map_or(E_FAIL, HRESULT),
        Err(e) => {
            crate::log_warn!("styler: attach helper not started ({e}); attaching in process");
            super::styler::initialize(pid, dll, init)
        }
    }
}

/// `main`, before anything else starts: `Some(exit code)` when this process is the attach child.
pub fn child(args: &[String]) -> Option<i32> {
    let [flag, pid, dll, init] = args else { return None };
    if flag != ARG {
        return None;
    }
    let pid = pid.parse().ok()?;
    Some(super::styler::initialize(pid, Path::new(dll), init).0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_exact_form_is_the_child() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(super::child(&s(&[])), None);
        assert_eq!(super::child(&s(&["--settings"])), None);
        assert_eq!(super::child(&s(&["--xaml-attach", "1", "x.dll"])), None);
        assert_eq!(super::child(&s(&["--xaml-attach", "nope", "x.dll", "islet1 1 2 3"])), None);
    }
}
