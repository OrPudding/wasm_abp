//! Standard WASI sockets reuse the client's existing plugin permission broker.
use crate::component::{ComponentBridge, ComponentInstanceContext};
use std::sync::Arc;
use wasmtime::component::{Accessor, Linker};
use wasmtime_wasi::{
    p3::bindings::sockets::{ip_name_lookup, types},
    WasiCtxBuilder,
};

pub fn configure(builder: &mut WasiCtxBuilder, bridge: Arc<ComponentBridge>) {
    builder
        .allow_tcp(true)
        .allow_udp(true)
        .allow_ip_name_lookup(true)
        .socket_addr_check(move |address, usage| {
            let bridge = bridge.clone();
            Box::pin(async move {
                bridge
                    .request(
                        "wasi-network.authorize".into(),
                        serde_json::json!([
                            address.ip().to_string(),
                            address.port(),
                            format!("{usage:?}")
                        ]),
                    )
                    .await
                    .is_ok_and(|value| value == true)
            })
        });
}
impl wasmtime::component::HasData for ComponentInstanceContext {
    type Data<'a> = &'a mut ComponentInstanceContext;
}
impl ip_name_lookup::Host for ComponentInstanceContext {}
impl ip_name_lookup::HostWithStore<ComponentInstanceContext> for ComponentInstanceContext {
    async fn resolve_addresses(
        store: &Accessor<ComponentInstanceContext, Self>,
        name: String,
    ) -> wasmtime::Result<Result<Vec<types::IpAddress>, ip_name_lookup::ErrorCode>> {
        let bridge = store.with(|mut access| access.get().bridge.clone());
        let result = bridge
            .request("wasi-network.resolve".into(), serde_json::json!([name]))
            .await;
        match result {
            Ok(serde_json::Value::Array(values)) => {
                let mut addresses = Vec::new();
                for value in values {
                    if let Some(ip) = value
                        .as_str()
                        .and_then(|text| text.parse::<std::net::IpAddr>().ok())
                    {
                        addresses.push(types::IpAddress::from(ip));
                    }
                }
                Ok(Ok(addresses))
            }
            _ => Ok(Err(ip_name_lookup::ErrorCode::AccessDenied)),
        }
    }
}
pub fn add_resolver(linker: &mut Linker<ComponentInstanceContext>) -> wasmtime::Result<()> {
    linker.allow_shadowing(true);
    ip_name_lookup::add_to_linker::<ComponentInstanceContext, ComponentInstanceContext>(
        linker,
        |ctx| ctx,
    )?;
    linker.allow_shadowing(false);
    Ok(())
}
pub(crate) fn add_p2_compat(linker: &mut Linker<ComponentInstanceContext>) -> wasmtime::Result<()> {
    use wasmtime_wasi::{
        cli::{WasiCli, WasiCliView},
        filesystem::{WasiFilesystem, WasiFilesystemView},
        p2::{
            self,
            bindings::{cli, filesystem, random},
        },
        random::{WasiRandom, WasiRandomView},
    };
    p2::add_to_linker_proxy_interfaces_async(linker)?;
    filesystem::types::add_to_linker::<_, WasiFilesystem>(linker, WasiFilesystemView::filesystem)?;
    filesystem::preopens::add_to_linker::<_, WasiFilesystem>(
        linker,
        WasiFilesystemView::filesystem,
    )?;
    random::insecure::add_to_linker::<_, WasiRandom>(linker, WasiRandomView::random)?;
    random::insecure_seed::add_to_linker::<_, WasiRandom>(linker, WasiRandomView::random)?;
    cli::exit::add_to_linker::<_, WasiCli>(linker, WasiCliView::cli)?;
    cli::environment::add_to_linker::<_, WasiCli>(linker, WasiCliView::cli)?;
    cli::terminal_input::add_to_linker::<_, WasiCli>(linker, WasiCliView::cli)?;
    cli::terminal_output::add_to_linker::<_, WasiCli>(linker, WasiCliView::cli)?;
    cli::terminal_stdin::add_to_linker::<_, WasiCli>(linker, WasiCliView::cli)?;
    cli::terminal_stdout::add_to_linker::<_, WasiCli>(linker, WasiCliView::cli)?;
    cli::terminal_stderr::add_to_linker::<_, WasiCli>(linker, WasiCliView::cli)?;
    Ok(())
}
