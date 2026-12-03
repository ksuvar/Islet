//! Read-only diagnostics for the Controls tab on a real PC. Changes nothing.
//! Run: `cargo test controls_probe -- --ignored --nocapture`

use super::*;

#[test]
#[ignore = "reads this PC's radios and displays"]
fn controls_probe() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    println!("access: {:?}", Radio::RequestAccessAsync().and_then(wait).map(|s| s.0));
    match Radio::GetRadiosAsync().and_then(wait) {
        Ok(v) => {
            println!("radios: {}", v.Size().unwrap_or(0));
            for r in v {
                let h = TypedEventHandler::new(|_: Ref<Radio>, _: Ref<IInspectable>| Ok(()));
                let tok = r.StateChanged(&h);
                println!("  {:?} kind={:?} state={:?} events={:?}", r.Name(), r.Kind().map(|k| k.0), r.State().map(|s| s.0), tok.as_ref().map(|_| ()));
                if let Ok(t) = tok {
                    let _ = r.RemoveStateChanged(t);
                }
            }
        }
        Err(e) => println!("radios: {e}"),
    }
    println!("device selector radios: {:?}", Radio::GetDeviceSelector().and_then(|s| {
        windows::Devices::Enumeration::DeviceInformation::FindAllAsyncAqsFilter(&s).and_then(wait).and_then(|c| c.Size())
    }));
    println!("wlan: {:?}", wlan::get());
    println!("focus mgr: {:?}", focus::get());
    for d in hdr::displays() {
        println!("display {} internal={} hdr={} sdr={:?}", String::from_utf16_lossy(&d.gdi).trim_end_matches('\0'), d.internal, d.hdr, hdr::get(&d));
    }
}
