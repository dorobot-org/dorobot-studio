//! Metal imports the window's BGRA IOSurface and draws PBR output directly
//! into it. Queue completion precedes the frame notification on the pipe.
use kiss3d::prelude::Context;
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {}
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLCreateSystemDefaultDevice, MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor,
    MTLTextureType, MTLTextureUsage,
};
use std::{
    error::Error,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
static PREPARED: AtomicBool = AtomicBool::new(false);
pub struct AdapterInfo {
    pub adapter: String,
    pub luid: [i64; 2],
}

fn registry_parts(id: u64) -> [i64; 2] {
    [i64::from(id as u32), i64::from((id >> 32) as u32)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_identity_preserves_both_unsigned_halves() {
        assert_eq!(registry_parts(0xfedc_ba98_8765_4321), [0x8765_4321, 0xfedc_ba98]);
    }

    #[test]
    fn surface_identity_rejects_invalid_ids_without_opening_metal() {
        assert!(validate_slot(0).is_err());
        assert!(validate_slot(u32::MAX as u64 + 1).is_err());
        assert!(validate_slot(1).is_ok());
        assert!(validate_slot(u32::MAX as u64).is_ok());
    }
}

pub fn validate_slot(key: u64) -> Result<()> {
    if key == 0 || key > u32::MAX as u64 {
        return Err("Invalid window IOSurface ID".into());
    }
    Ok(())
}

pub fn window_luid(key: u64) -> Result<[i64; 2]> {
    validate_slot(key)?;
    IOSurfaceRef::lookup(key as u32).ok_or("Window IOSurface is unavailable")?;
    // The pinned Makepad Metal backend calls this same system API for its
    // MTLDevice. Use its registry ID to select the matching wgpu adapter.
    let device = MTLCreateSystemDefaultDevice().ok_or("No system Metal device")?;
    Ok(registry_parts(device.registryID()))
}

pub fn ensure_prepared() -> Result<()> {
    if !PREPARED.load(Ordering::Acquire) {
        return Err("Prepare the Metal display worker before rendering".into());
    }
    Ok(())
}

pub fn prepare(expected: Option<[i64; 2]>) -> Result<AdapterInfo> {
    if Context::is_initialized() {
        return Err("Metal renderer already initialized".into());
    }
    let system = MTLCreateSystemDefaultDevice().ok_or("No system Metal device")?;
    let wanted = expected.unwrap_or_else(|| registry_parts(system.registryID()));
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::METAL))
        .into_iter()
        .find(|adapter| {
            unsafe { adapter.as_hal::<wgpu::hal::api::Metal>() }
                .is_some_and(|hal| registry_parts(hal.raw_device().registryID()) == wanted)
        })
        .ok_or("No Metal adapter matches the window registry ID")?;
    let name = adapter.get_info().name;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("Nexus isolated Metal display worker"),
        required_limits: adapter.limits(),
        required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
        ..Default::default()
    }))?;
    Context::init(
        instance,
        device,
        queue,
        adapter,
        wgpu::TextureFormat::Rgba8Unorm,
    );
    PREPARED.store(true, Ordering::Release);
    Ok(AdapterInfo {
        adapter: name,
        luid: wanted,
    })
}

pub struct Output {
    pub width: u32,
    pub height: u32,
    pub key: u64,
    pub luid: [i64; 2],
    view: wgpu::TextureView,
    pipeline: wgpu::RenderPipeline,
}

impl Output {
    pub fn new(c: &Context, width: u32, height: u32, key: u64) -> Result<Self> {
        ensure_prepared()?;
        validate_slot(key)?;
        let surface = IOSurfaceRef::lookup(key as u32).ok_or("Retired IOSurface")?;
        if surface.width() != width as usize
            || surface.height() != height as usize
            || surface.pixel_format() != u32::from_be_bytes(*b"BGRA")
            || surface.bytes_per_element() != 4
        {
            return Err("Window IOSurface dimensions or BGRA format changed".into());
        }
        let hal = unsafe { c.device.as_hal::<wgpu::hal::api::Metal>() }.ok_or("Expected Metal")?;
        let device = hal.raw_device();
        let luid = registry_parts(device.registryID());
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                width as usize,
                height as usize,
                false,
            )
        };
        descriptor.setStorageMode(MTLStorageMode::Shared);
        descriptor.setUsage(MTLTextureUsage::RenderTarget);
        let raw = device
            .newTextureWithDescriptor_iosurface_plane(&descriptor, &surface, 0)
            .ok_or("Metal could not import the window's BGRA IOSurface")?;
        drop(hal);
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let hal_texture = unsafe {
            wgpu::hal::metal::Device::texture_from_raw(
                raw,
                format,
                MTLTextureType::Type2D,
                1,
                1,
                size.into(),
                None,
            )
        };
        let target = unsafe {
            c.device.create_texture_from_hal::<wgpu::hal::api::Metal>(
                hal_texture,
                &wgpu::TextureDescriptor {
                    label: Some("Nexus window IOSurface"),
                    size,
                    format,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                },
                wgpu::TextureUses::UNINITIALIZED,
            )
        };
        Ok(Self {
            width,
            height,
            key,
            luid,
            view: target.create_view(&Default::default()),
            pipeline: crate::display_blit::pipeline(c),
        })
    }

    pub fn blit(&self, c: &Context, source: &wgpu::TextureView) -> Result<f64> {
        let start = Instant::now();
        let encoder = crate::display_blit::encode(c, &self.pipeline, source, &self.view);
        let serial = c.queue.submit([encoder.finish()]);
        c.device.poll(wgpu::PollType::Wait {
            submission_index: Some(serial),
            timeout: Some(Duration::from_secs(2)),
        })?;
        Ok(start.elapsed().as_secs_f64() * 1000.)
    }
}
