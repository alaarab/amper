//! Windows shader compiler selection shared by windowed and offscreen renderers.
use wgpu::{Instance, InstanceDescriptor};

#[cfg(any(windows, test))]
use wgpu::Dx12Compiler;

#[cfg(any(windows, test))]
fn compiler(local: Option<&std::path::Path>, value: Option<&str>) -> Dx12Compiler {
    // Even an explicit DXC or Auto request must never search PATH.
    match value.and_then(|v| v.parse().ok()) {
        Some(Dx12Compiler::Fxc) => return Dx12Compiler::Fxc,
        Some(Dx12Compiler::StaticDxc) => return Dx12Compiler::StaticDxc,
        _ => {}
    }
    match local.filter(|p| p.is_absolute()).and_then(|p| p.to_str()) {
        Some(path) => Dx12Compiler::DynamicDxc {
            dxc_path: path.into(),
        },
        None => Dx12Compiler::Fxc,
    }
}

/// The selected adapter and its optional window resources.
pub struct Selected<T> {
    /// Instance the adapter belongs to, built with the compiler `dxc` reports.
    pub instance: Instance,
    /// Adapter the caller's selection returned.
    pub adapter: wgpu::Adapter,
    /// What the selection made alongside the adapter, such as the window's surface.
    pub target: T,
    /// Whether the instance's D3D12 backend compiles shaders with DXC. Always false outside Windows.
    pub dxc: bool,
}

/// Run normal selection first. Only investigate a missing backend after failure or CPU selection.
pub async fn create<T, E>(
    descriptor: impl Fn() -> InstanceDescriptor,
    select: impl AsyncFn(&Instance) -> Result<(wgpu::Adapter, T), E>,
) -> Result<Selected<T>, E> {
    let desc = descriptor();
    #[cfg(windows)]
    let (desc, dxc, local_dxc) = {
        let mut desc = desc;
        let local = std::env::current_exe()
            .ok()
            .map(|exe| exe.with_file_name("dxcompiler.dll"))
            .filter(|p| p.is_file());
        let choice = compiler(
            local.as_deref(),
            std::env::var("WGPU_DX12_COMPILER").ok().as_deref(),
        );
        let local_dxc = matches!(choice, Dx12Compiler::DynamicDxc { .. })
            && desc.backends.contains(wgpu::Backends::DX12);
        let dxc = !matches!(choice, Dx12Compiler::Fxc);
        desc.backend_options.dx12.shader_compiler = choice;
        (desc, dxc, local_dxc)
    };
    #[cfg(not(windows))]
    let dxc = false;
    let instance = Instance::new(desc);
    let result = select(&instance).await;
    #[cfg(windows)]
    if local_dxc
        && !result
            .as_ref()
            .is_ok_and(|(adapter, _)| adapter.get_info().device_type != wgpu::DeviceType::Cpu)
        && instance
            .enumerate_adapters(wgpu::Backends::DX12)
            .await
            .is_empty()
    {
        drop(result);
        drop(instance);
        eprintln!("Amper: no usable D3D12 adapter or surface with local DXC, retrying with FXC");
        let mut desc = descriptor();
        desc.backend_options.dx12.shader_compiler = Dx12Compiler::Fxc;
        let instance = Instance::new(desc);
        let (adapter, target) = select(&instance).await?;
        return Ok(Selected {
            instance,
            adapter,
            target,
            dxc: false,
        });
    }
    let (adapter, target) = result?;
    Ok(Selected {
        instance,
        adapter,
        target,
        dxc,
    })
}

/// Select a default offscreen adapter for native tools and examples.
#[cfg(not(target_arch = "wasm32"))]
pub fn offscreen() -> Result<Selected<()>, wgpu::RequestAdapterError> {
    pollster::block_on(create(
        InstanceDescriptor::new_without_display_handle_from_env,
        async |instance| {
            let adapter = instance.request_adapter(&Default::default()).await?;
            Ok((adapter, ()))
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_search_path() {
        for value in [None, Some("auto"), Some("DXC"), Some("dynamicdxc")] {
            assert!(matches!(compiler(None, value), Dx12Compiler::Fxc));
            assert!(matches!(
                compiler(Some("dxcompiler.dll".as_ref()), value),
                Dx12Compiler::Fxc
            ));
        }
    }

    #[test]
    fn prefer_local_unless_overridden() {
        let path = std::env::current_dir().unwrap().join("dxcompiler.dll");
        for value in [None, Some("auto"), Some("dxc")] {
            assert!(
                matches!(compiler(Some(&path), value), Dx12Compiler::DynamicDxc { dxc_path } if dxc_path == path.to_str().unwrap())
            );
        }
        assert!(matches!(
            compiler(Some(&path), Some("FXC")),
            Dx12Compiler::Fxc
        ));
    }
}
