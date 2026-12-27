//! Minimal Windows COM bindings for IPolicyConfig / IPolicyConfigVista to switch default audio
//! endpoints without administrator rights (same mechanism used by SoundSwitch / EarTrumpet).
use std::ffi::c_void;
use windows::Win32::Media::Audio::ERole;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, Result};

/// CLSID_CPolicyConfigClient {870af99c-171d-4f9e-af0d-e63df40c2bc9}
const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
/// IID_IPolicyConfig (Win7 / Win8 / Win10 / Win11) {f8679f50-850a-41cf-9c72-430f290290c8}
const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
/// IID_IPolicyConfigVista (fallback) {568b9108-44bf-40b4-9006-86afe5b5a620}
const IID_POLICY_CONFIG_VISTA: GUID = GUID::from_u128(0x568b9108_44bf_40b4_9006_86afe5b5a620);

type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
type SetDefaultEndpointFn = unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT;

struct ComPtr {
    raw: *mut c_void,
    set_default_slot: usize,
}

impl ComPtr {
    unsafe fn vtable_slot(&self, index: usize) -> *const c_void {
        let vtbl = unsafe { *(self.raw as *const *const *const c_void) };
        unsafe { *vtbl.add(index) }
    }

    fn set_default_endpoint(&self, device_id: &str, role: ERole) -> Result<()> {
        let wide = HSTRING::from(device_id);
        let hr = unsafe {
            let f: SetDefaultEndpointFn = std::mem::transmute(self.vtable_slot(self.set_default_slot));
            f(self.raw, PCWSTR(wide.as_ptr()), role)
        };
        hr.ok()
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                let release: ReleaseFn = std::mem::transmute(self.vtable_slot(2));
                release(self.raw);
            }
        }
    }
}

fn open_policy_config() -> Result<ComPtr> {
    unsafe {
        let unk: IUnknown = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
        let mut raw: *mut c_void = std::ptr::null_mut();
        // IPolicyConfig (Win7+): slot 13 is SetDefaultEndpoint.
        let hr = (unk.vtable().QueryInterface)(unk.as_raw(), &IID_POLICY_CONFIG, &mut raw);
        if hr.is_ok() && !raw.is_null() {
            return Ok(ComPtr { raw, set_default_slot: 13 });
        }
        // Fallback: IPolicyConfigVista omits ResetDeviceFormat, so slot 12 is SetDefaultEndpoint.
        let hr = (unk.vtable().QueryInterface)(unk.as_raw(), &IID_POLICY_CONFIG_VISTA, &mut raw);
        if hr.is_ok() && !raw.is_null() {
            return Ok(ComPtr { raw, set_default_slot: 12 });
        }
        Err(hr.into())
    }
}

/// Switches Windows' default audio endpoint for the given roles.
pub fn set_default_endpoint(device_id: &str, roles: &[ERole]) -> Result<()> {
    let client = open_policy_config()?;
    for &role in roles {
        client.set_default_endpoint(device_id, role)?;
    }
    Ok(())
}
