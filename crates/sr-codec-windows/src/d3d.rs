//! Shared D3D11 and MFT helpers for `sr-codec-windows` (Windows only).
//!
//! Centralising device creation and MFT enumeration here keeps the encoder
//! and decoder modules small and avoids duplicated unsafe blocks.

#![cfg(target_os = "windows")]

use sr_core::{Error, Result};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;

/// Create a hardware D3D11 device and immediate context.
/// # Examples
///
/// ```ignore
/// // Call `create_device` with valid arguments.
/// let _ = create_device();
/// ```
pub fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    // SAFETY: D3D11CreateDevice with null adapter + hardware driver type;
    // out-pointers are valid stack slots. No untrusted input.
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = D3D_FEATURE_LEVEL_11_0;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE(std::ptr::null_mut()),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut feature_level),
            Some(&mut context),
        )
        .map_err(|e| Error::platform(e.to_string()))?;
        let device = device.ok_or_else(|| Error::platform("no d3d11 device"))?;
        let context = context.ok_or_else(|| Error::platform("no d3d11 context"))?;
        let _ = feature_level;
        Ok((device, context))
    }
}

/// Count MFTs for `category` matching the given input/output type info.
/// # Examples
///
/// ```ignore
/// // Call `count_mfts` with valid arguments.
/// let _ = count_mfts();
/// ```
pub fn count_mfts(
    category: windows::core::GUID,
    input: &MFT_REGISTER_TYPE_INFO,
    output: &MFT_REGISTER_TYPE_INFO,
) -> Result<u32> {
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: MFTEnumEx with valid stack register-type-info and out-pointers;
    // inputs are constants, not peer data.
    unsafe {
        MFTEnumEx(
            category,
            MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
            Some(input),
            Some(output),
            &mut activates,
            &mut count,
        )
        .map_err(|e| Error::platform(e.to_string()))?;
    }
    // Release the activate array allocated by MFTEnumEx (CoTaskMemAlloc).
    // Configure-time only, but leaking it on every configure() accumulates.
    if !activates.is_null() {
        // SAFETY: activates was allocated by MFTEnumEx via CoTaskMemAlloc.
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(activates as *const _)) };
    }
    Ok(count)
}
