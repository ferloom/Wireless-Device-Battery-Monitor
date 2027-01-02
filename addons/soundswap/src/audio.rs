//! Windows Core Audio (WASAPI) endpoint enumeration, live notifications,
//! and default endpoint switching via IPolicyConfig.
use crate::logic::{AudioDevice, Flow, SwitchRole, classify_form};
use crate::policy_config;
use std::sync::mpsc::Sender;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, eCapture,
    eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Variant::VT_UI4;
use windows::core::{GUID, HSTRING, PCWSTR, Result};

/// PKEY_AudioEndpoint_FormFactor {1da5d803-d492-4edd-8c23-e0c0ffee7f0e}, pid 0
const PKEY_ENDPOINT_FORM_FACTOR: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e), pid: 0 };

#[derive(Clone, Debug)]
pub enum AudioEvent {
    TopologyChanged,
}

fn id_of(dev: &IMMDevice) -> Result<String> {
    unsafe {
        let pw = dev.GetId()?;
        let s = pw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(pw.0 as *const _));
        Ok(s)
    }
}

fn friendly_name(dev: &IMMDevice) -> String {
    unsafe {
        dev.OpenPropertyStore(STGM_READ)
            .and_then(|p| p.GetValue(&PKEY_Device_FriendlyName))
            .map(|v| v.to_string())
            .unwrap_or_default()
    }
}

fn form_factor(dev: &IMMDevice) -> Option<u32> {
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let mut pv = store.GetValue(&PKEY_ENDPOINT_FORM_FACTOR).ok()?;
        let val = if pv.Anonymous.Anonymous.vt == VT_UI4 {
            Some(pv.Anonymous.Anonymous.Anonymous.ulVal)
        } else {
            None
        };
        let _ = PropVariantClear(&mut pv);
        val
    }
}

pub fn enumerate(flow: Flow) -> Result<Vec<AudioDevice>> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let data_flow = match flow {
            Flow::Output => eRender,
            Flow::Input => eCapture,
        };
        let coll = enumerator.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE)?;
        let count = coll.GetCount()?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(dev) = coll.Item(i)
                && let Ok(id) = id_of(&dev)
                && !id.is_empty()
            {
                let name = friendly_name(&dev);
                let form = classify_form(flow, form_factor(&dev), &name);
                out.push(AudioDevice { id, name, flow, form });
            }
        }
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }
}

pub fn default_device_id(flow: Flow) -> Option<String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let data_flow = match flow {
            Flow::Output => eRender,
            Flow::Input => eCapture,
        };
        let dev = enumerator.GetDefaultAudioEndpoint(data_flow, eConsole).ok()?;
        id_of(&dev).ok().filter(|s| !s.is_empty())
    }
}

pub fn lookup_name_by_id(device_id: &str) -> Option<String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = enumerator.GetDevice(&HSTRING::from(device_id)).ok()?;
        let name = friendly_name(&dev);
        (!name.trim().is_empty()).then_some(name)
    }
}

pub fn switch_to(device_id: &str, mode: SwitchRole) -> Result<()> {
    let roles: &[ERole] = match mode {
        SwitchRole::DefaultAndCommunications => &[eConsole, eMultimedia, eCommunications],
        SwitchRole::DefaultOnly => &[eConsole, eMultimedia],
    };
    policy_config::set_default_endpoint(device_id, roles)
}

#[windows_core::implement(IMMNotificationClient)]
struct DeviceNotifier {
    tx: Sender<AudioEvent>,
}

impl IMMNotificationClient_Impl for DeviceNotifier_Impl {
    fn OnDeviceStateChanged(&self, _device_id: &PCWSTR, _new_state: DEVICE_STATE) -> Result<()> {
        let _ = self.tx.send(AudioEvent::TopologyChanged);
        Ok(())
    }

    fn OnDeviceAdded(&self, _device_id: &PCWSTR) -> Result<()> {
        let _ = self.tx.send(AudioEvent::TopologyChanged);
        Ok(())
    }

    fn OnDeviceRemoved(&self, _device_id: &PCWSTR) -> Result<()> {
        let _ = self.tx.send(AudioEvent::TopologyChanged);
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, _role: ERole, _default_id: &PCWSTR) -> Result<()> {
        let _ = self.tx.send(AudioEvent::TopologyChanged);
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _device_id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

pub struct TopologyWatcher {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl TopologyWatcher {
    pub fn start(tx: Sender<AudioEvent>) -> Result<Self> {
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IMMNotificationClient = DeviceNotifier { tx }.into();
            enumerator.RegisterEndpointNotificationCallback(&client)?;
            Ok(Self { enumerator, client })
        }
    }
}

impl Drop for TopologyWatcher {
    fn drop(&mut self) {
        let _ = unsafe { self.enumerator.UnregisterEndpointNotificationCallback(&self.client) };
    }
}
