//! Optional Windows display transport. The UI owns the named destination slot.
//! No sensor channels, physics state, CPU pixels, or Makepad copy helper here.
use kiss3d::prelude::Context;
use std::{
    error::Error,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, GENERIC_ALL, HANDLE, HMODULE},
        Graphics::{Direct3D::*, Direct3D11::*, Direct3D12::*, Dxgi::{Common::*, *}},
    },
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
static PREPARED: AtomicBool = AtomicBool::new(false);

pub struct AdapterInfo {
    pub adapter: String,
    /// Unsigned LowPart followed by signed HighPart, represented as JSON integers.
    pub luid: [i64; 2],
}

fn valid_luid(luid: [i64; 2]) -> bool {
    u32::try_from(luid[0]).is_ok() && i32::try_from(luid[1]).is_ok()
}

fn adapter_luid(adapter: &wgpu::Adapter) -> Result<[i64; 2]> {
    let raw = unsafe { adapter.as_hal::<wgpu::hal::api::Dx12>() }
        .ok_or("Display adapter is not DX12")?;
    let luid = unsafe { raw.raw_adapter().GetDesc2()? }.AdapterLuid;
    Ok([i64::from(luid.LowPart), i64::from(luid.HighPart)])
}

pub fn prepare(expected: Option<[i64; 2]>) -> Result<AdapterInfo> {
    if expected.is_some_and(|luid| !valid_luid(luid)) {
        return Err("Adapter LUID must contain unsigned LowPart and signed HighPart".into());
    }
    if Context::is_initialized() {
        return Err("Prepare GPU display before constructing the owning renderer".into());
    }
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = if let Some(expected) = expected {
        pollster::block_on(instance.enumerate_adapters(wgpu::Backends::DX12))
            .into_iter()
            .find(|adapter| adapter_luid(adapter).ok() == Some(expected))
            .ok_or("No DX12 adapter matches the UI adapter LUID")?
    } else {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))?
    };
    let luid = adapter_luid(&adapter)?;
    let name = adapter.get_info().name;
    let features = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("Nexus isolated display worker"),
        required_limits: adapter.limits(),
        required_features: features,
        ..Default::default()
    }))?;
    Context::init(instance, device, queue, adapter, wgpu::TextureFormat::Rgba8Unorm);
    PREPARED.store(true, Ordering::Release);
    Ok(AdapterInfo { adapter: name, luid })
}

pub fn ensure_prepared() -> Result<()> {
    if !PREPARED.load(Ordering::Acquire) {
        return Err("Call prepare_gpu_display before constructing this display worker's renderer".into());
    }
    Ok(())
}

pub fn validate_slot(key: u64) -> Result<()> {
    if key >> 32 == 0 || key as u32 == 0 {
        return Err("gpu_slot must be a nonzero UI-owned Makepad PID/serial key".into());
    }
    Ok(())
}

fn slot_name(key: u64) -> Vec<u16> {
    format!("Local\\makepad-hal-{}-{}", key >> 32, key as u32)
        .encode_utf16().chain(Some(0)).collect()
}

/// Resolve the exporting device using the actual window slot. An unrelated
/// default device can select a different GPU on a hybrid laptop.
pub fn window_luid(key: u64) -> Result<[i64; 2]> {
    validate_slot(key)?;
    let name = slot_name(key);
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut index = 0;
    loop {
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(error.into()),
        };
        index += 1;
        let mut device = None;
        unsafe {
            if D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION,
                Some(&mut device), None, None).is_err() { continue; }
        }
        let Some(device) = device else { continue };
        let device: ID3D11Device1 = device.cast()?;
        if unsafe { device.OpenSharedResourceByName::<_, ID3D11Texture2D>(PCWSTR(name.as_ptr()),
            (DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0) as u32) }.is_ok() {
            let luid = unsafe { adapter.GetDesc1()? }.AdapterLuid;
            return Ok([i64::from(luid.LowPart), i64::from(luid.HighPart)]);
        }
    }
    Err("No DXGI adapter can open the exported window slot".into())
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
}

struct Held<'a>(&'a IDXGIKeyedMutex);
impl<'a> Held<'a> {
    fn acquire(mutex: &'a IDXGIKeyedMutex) -> Result<Self> {
        // WAIT_TIMEOUT and WAIT_ABANDONED are nonzero success HRESULTs.
        let status = unsafe { (mutex.vtable().AcquireSync)(mutex.as_raw(), 0, 1000) };
        if status.0 != 0 { return Err(format!("Display slot ownership unavailable: {status:?}").into()); }
        Ok(Self(mutex))
    }
}
impl Drop for Held<'_> {
    fn drop(&mut self) { unsafe { let _ = self.0.ReleaseSync(0); } }
}

fn texture(device: &ID3D11Device, desc: &D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
    let mut out = None;
    unsafe { device.CreateTexture2D(desc, None, Some(&mut out))?; }
    Ok(out.ok_or("D3D11 did not create a texture")?)
}

/// One private DX12/D3D11 conversion resource and one imported UI slot.
/// Changing key or dimensions drops this entire lease before opening another.
pub struct Output {
    pub width: u32,
    pub height: u32,
    pub key: u64,
    pub luid: [i64; 2],
    target: wgpu::Texture,
    view: wgpu::TextureView,
    pipeline: wgpu::RenderPipeline,
    d11: ID3D11Device,
    ctx: ID3D11DeviceContext,
    source: ID3D11Texture2D,
    slot: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
    query: ID3D11Query,
    _source_handle: Handle,
}

impl Output {
    pub fn new(c: &Context, width: u32, height: u32, key: u64) -> Result<Self> {
        ensure_prepared()?;
        validate_slot(key)?;
        let hal = unsafe { c.device.as_hal::<wgpu::hal::api::Dx12>() }
            .ok_or("GPU display requires a DX12 context")?;
        let raw = hal.raw_device().clone();
        let luid = unsafe { raw.GetAdapterLuid() };
        drop(hal);
        let luid_pair = [i64::from(luid.LowPart), i64::from(luid.HighPart)];
        if adapter_luid(&c.adapter)? != luid_pair {
            return Err("DX12 device and selected adapter LUID differ".into());
        }
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1()? };
        let adapter: IDXGIAdapter = unsafe { factory.EnumAdapterByLuid(luid)? };
        let (mut d11, mut ctx) = (None, None);
        unsafe {
            D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION,
                Some(&mut d11), None, Some(&mut ctx))?;
        }
        let d11 = d11.ok_or("No D3D11 display device")?;
        let ctx = ctx.ok_or("No D3D11 display context")?;
        let d11v1: ID3D11Device1 = d11.cast()?;
        // The UI owns the NT name/handle. We only import a resource reference.
        // A resource on a different adapter is rejected by OpenSharedResourceByName.
        let slot: ID3D11Texture2D = unsafe {
            d11v1.OpenSharedResourceByName(PCWSTR(slot_name(key).as_ptr()),
                (DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0) as u32)?
        };
        let mut desc11 = D3D11_TEXTURE2D_DESC::default();
        unsafe { slot.GetDesc(&mut desc11); }
        if desc11.Width != width || desc11.Height != height || desc11.MipLevels != 1
            || desc11.ArraySize != 1 || desc11.SampleDesc.Count != 1
            || desc11.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err("UI slot must match the requested single-level BGRA8 dimensions".into());
        }
        let mutex: IDXGIKeyedMutex = slot.cast()?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: width as u64, Height: height,
            DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default()
        };
        let mut resource = None;
        unsafe { raw.CreateCommittedResource::<ID3D12Resource>(&heap, D3D12_HEAP_FLAG_SHARED,
            &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource)?; }
        let resource = resource.ok_or("No DX12 conversion resource")?;
        let source_handle = Handle(unsafe {
            raw.CreateSharedHandle(&resource, None, GENERIC_ALL.0, PCWSTR::null())?
        });
        let source = unsafe { d11v1.OpenSharedResource1::<ID3D11Texture2D>(source_handle.0)? };
        let td = wgpu::TextureDescriptor {
            label: Some("Nexus display RGBA/BGRA interop"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 }, mip_level_count: 1,
            sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let hal_texture = unsafe { wgpu::hal::dx12::Device::texture_from_raw(resource,
            td.format, td.dimension, td.size, 1, 1) };
        let target = unsafe { c.device.create_texture_from_hal::<wgpu::hal::api::Dx12>(
            hal_texture, &td, wgpu::TextureUses::UNINITIALIZED) };
        let view = target.create_view(&Default::default());
        let mut query = None;
        unsafe { d11.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut query))?; }
        let pipeline = crate::display_blit::pipeline(c);
        Ok(Self { width, height, key, luid: luid_pair, target, view, pipeline, d11, ctx,
            source, slot, mutex, query: query.ok_or("No GPU completion query")?, _source_handle: source_handle })
    }

    fn wait_copy(&self) -> Result<()> {
        unsafe { self.ctx.End(&self.query); self.ctx.Flush(); }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut done = 0u32;
            unsafe { self.ctx.GetData(&self.query, Some((&mut done as *mut u32).cast()), 4, 0)?; }
            if done != 0 { return Ok(()); }
            if Instant::now() >= deadline { return Err("Display GPU copy completion deadline".into()); }
            std::thread::yield_now();
        }
    }

    pub fn blit(&self, c: &Context, source: &wgpu::TextureView) -> Result<f64> {
        let start = Instant::now();
        let mut encoder = crate::display_blit::encode(c, &self.pipeline, source, &self.view);
        // For DX12, PRESENT maps this shared resource back to COMMON before D3D11 access.
        encoder.transition_resources(std::iter::empty(), std::iter::once(wgpu::TextureTransition {
            texture: &self.target, selector: None, state: wgpu::TextureUses::PRESENT,
        }));
        let submission = c.queue.submit([encoder.finish()]);
        c.device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(Duration::from_secs(2)) })?;
        // PBR work and the DX12 wait occur before taking the UI slot. The UI uses
        // AcquireSync(0, 0), so it never waits on this worker's completion query.
        let _held = Held::acquire(&self.mutex)?;
        unsafe { self.ctx.CopyResource(&self.slot, &self.source); }
        self.wait_copy()?;
        Ok(start.elapsed().as_secs_f64() * 1000.)
    }

    /// Opt-in diagnostics only. Never called by render(..., gpu_output=True).
    pub fn debug_rgb(&self) -> Result<Vec<u8>> {
        let desc = D3D11_TEXTURE2D_DESC { Width: self.width, Height: self.height, MipLevels: 1,
            ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_STAGING,
            BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0 };
        let staging = texture(&self.d11, &desc)?;
        {
            let _held = Held::acquire(&self.mutex)?;
            unsafe { self.ctx.CopyResource(&staging, &self.slot); }
            self.wait_copy()?;
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { self.ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?; }
        let mut rgb = Vec::with_capacity(self.width as usize * self.height as usize * 3);
        unsafe {
            for y in 0..self.height as usize {
                let row = std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize), self.width as usize * 4);
                for p in row.chunks_exact(4) { rgb.extend_from_slice(&[p[2], p[1], p[0]]); }
            }
            self.ctx.Unmap(&staging, 0);
        }
        Ok(rgb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luid_json_convention_preserves_unsigned_low_and_signed_high() {
        assert!(valid_luid([u32::MAX as i64, i32::MIN as i64]));
        assert!(!valid_luid([-1, 0]));
        assert!(!valid_luid([0, i32::MAX as i64 + 1]));
    }

    #[test]
    fn named_slot_rejects_missing_owner_or_serial_without_opening_a_device() {
        for key in [0, 123, 123u64 << 32] { assert!(validate_slot(key).is_err()); }
        let key = (123u64 << 32) | 456;
        assert!(validate_slot(key).is_ok());
        assert_eq!(String::from_utf16(&slot_name(key)).unwrap(), "Local\\makepad-hal-123-456\0");
    }
}
