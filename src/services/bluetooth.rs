//! Bluetooth connect / disconnect of paired devices (classic and LE), event-driven with a
//! `Windows.Devices.Enumeration` association-endpoint watcher (`System.Devices.Aep.IsConnected` updates).
//! On connect the battery level is read once from the device's PnP nodes (the property Windows' own
//! Bluetooth settings show; absent for devices that do not report one).
//!
//! Sends `Event::Custom("bluetooth", {"name", "connected", "battery": 0..100 | null})`. The initial enumeration
//! is silent; only changes after it are reported.

use super::{ServiceCtx, call};
use crate::event::{Event, Sender};
use std::collections::HashMap;
use windows::Devices::Enumeration::*;
use windows::Foundation::Collections::IIterable;
use windows::Foundation::{IPropertyValue, TypedEventHandler};
use windows::core::*;

pub const ID: &str = "bluetooth";
const CONNECTED: &str = "System.Devices.Aep.IsConnected";
const CONTAINER: &str = "System.Devices.Aep.ContainerId";
/// Battery level (percent, byte) Windows stores on Bluetooth device nodes.
const BATTERY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";
/// Paired classic Bluetooth OR Bluetooth LE association endpoints.
const AQS: &str = "(System.Devices.Aep.ProtocolId:=\"{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}\" OR \
    System.Devices.Aep.ProtocolId:=\"{bb7bb05e-5972-42b5-94fc-76eaa7084d49}\") AND \
    System.Devices.Aep.IsPaired:=System.StructuredQueryType.Boolean#True";

pub fn event(name: &str, connected: bool, battery: Option<u8>) -> Event {
    Event::Custom("bluetooth", serde_json::json!({ "name": name, "connected": connected, "battery": battery }))
}

struct Dev {
    name: String,
    container: Option<GUID>,
    connected: bool,
}

#[derive(Default)]
pub struct Bluetooth {
    out: Option<Sender>,
    watcher: Option<(DeviceWatcher, [i64; 3])>,
    devs: HashMap<String, Dev>,
    /// The initial enumeration finished: later changes are news.
    ready: bool,
}

fn prop<T>(map: &windows::Foundation::Collections::IMapView<HSTRING, IInspectable>, key: &str, f: impl Fn(&IPropertyValue) -> Result<T>) -> Option<T> {
    let v = map.Lookup(&HSTRING::from(key)).ok()?;
    f(&v.cast::<IPropertyValue>().ok()?).ok()
}

impl super::Service for Bluetooth {
    fn start(&mut self, ctx: &ServiceCtx) -> Result<()> {
        self.out = Some(ctx.out.clone());
        let props = IIterable::<HSTRING>::from(vec![HSTRING::from(CONNECTED), HSTRING::from(CONTAINER)]);
        let w = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
            &HSTRING::from(AQS),
            &props,
            DeviceInformationKind::AssociationEndpoint,
        )?;
        // WinRT callbacks only queue work for the service thread.
        let added = w.Added(&TypedEventHandler::new(|_, info: Ref<DeviceInformation>| {
            if let Some(i) = info.as_ref() {
                let id = i.Id()?.to_string_lossy();
                let name = i.Name()?.to_string_lossy();
                let p = i.Properties()?;
                let connected = prop(&p, CONNECTED, |v| v.GetBoolean()).unwrap_or(false);
                let container = prop(&p, CONTAINER, |v| v.GetGuid());
                call::<Bluetooth>(ID, move |b| b.added(id, name, container, connected));
            }
            Ok(())
        }))?;
        let updated = w.Updated(&TypedEventHandler::new(|_, u: Ref<DeviceInformationUpdate>| {
            if let Some(u) = u.as_ref() {
                let id = u.Id()?.to_string_lossy();
                if let Some(c) = prop(&u.Properties()?, CONNECTED, |v| v.GetBoolean()) {
                    call::<Bluetooth>(ID, move |b| b.connected(&id, c));
                }
            }
            Ok(())
        }))?;
        let done = w.EnumerationCompleted(&TypedEventHandler::new(|_, _| {
            call::<Bluetooth>(ID, |b| b.ready = true);
            Ok(())
        }))?;
        w.Start()?;
        self.watcher = Some((w, [added, updated, done]));
        Ok(())
    }

    fn stop(&mut self) {
        if let Some((w, [a, u, d])) = self.watcher.take() {
            let _ = w.RemoveAdded(a);
            let _ = w.RemoveUpdated(u);
            let _ = w.RemoveEnumerationCompleted(d);
            let _ = w.Stop();
        }
        self.devs.clear();
    }
}

impl Bluetooth {
    fn added(&mut self, id: String, name: String, container: Option<GUID>, connected: bool) {
        self.devs.insert(id.clone(), Dev { name, container, connected: false });
        if connected {
            self.connected(&id, true);
        }
    }

    fn connected(&mut self, id: &str, on: bool) {
        let ready = self.ready;
        let Some(d) = self.devs.get_mut(id) else { return };
        if d.connected == on {
            return;
        }
        d.connected = on;
        if !ready {
            return;
        }
        let battery = if on { d.container.and_then(battery) } else { None };
        crate::log_info!("bluetooth: {} connected={on} battery={battery:?}", d.name);
        if let Some(o) = &self.out {
            o.send(event(&d.name, on, battery));
        }
    }
}

/// Battery percent from any PnP node of the device container (one query, on connect only).
fn battery(container: GUID) -> Option<u8> {
    let aqs = HSTRING::from(format!("System.Devices.ContainerId:=\"{{{container:?}}}\""));
    let props = IIterable::<HSTRING>::from(vec![HSTRING::from(BATTERY)]);
    let op = DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(&aqs, &props).ok()?;
    let all = op.join().ok()?;
    all.into_iter().find_map(|d| prop(&d.Properties().ok()?, BATTERY, |v| v.GetUInt8()))
}
