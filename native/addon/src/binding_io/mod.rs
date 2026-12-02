use crate::event_push_ports::util::*;
use napi_derive::napi;

mod outbound;
mod pi;
mod providers;
mod streams;

fn promise(p: L<'_>, execute: Action) -> Result<L<'_>> {
    p.global()?
        .get(c"Promise")?
        .construct(&[function(p, "", 2, 2, execute)?])
}

fn finally<'a>(job: L<'a>, p: L<'a>, effect: Action) -> Result<L<'a>> {
    call(
        resolved(job)?,
        c"finally",
        &[function(p, "", 0, 0, effect)?],
    )
}

fn ignore(p: L<'_>) -> Result<L<'_>> {
    recover(p, p, |p, _| undef(p))
}

fn clear_timer<'a>(p: L<'a>, timer: L<'a>) -> Result<()> {
    p.global()?.get(c"clearTimeout")?.call_plain(&[timer])?;
    Ok(())
}

fn once(p: L<'_>) -> Result<L<'_>> {
    fields(p, &[("once", flag(p, true)?)])
}

#[napi]
pub fn host_binding_io(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("readUpstreamDiagnostic", 4, 4, streams::read_diagnostic),
            ("pumpOfficialStream", 3, 3, streams::pump),
            ("createOutboundFunctions", 1, 1, outbound::create),
            (
                "shutdownOutboundDispatcher",
                3,
                3,
                outbound::shutdown_dispatcher,
            ),
            ("probeProviderChild", 3, 3, providers::probe_child),
            ("createClaudeQuotaBridge", 3, 3, providers::quota_bridge),
            ("createClaudeUsageQueue", 0, 0, providers::usage_queue),
            (
                "createAccountSubscriptionQuery",
                1,
                1,
                providers::subscription_query,
            ),
            ("processProbeApi", 1, 1, providers::process_probe),
            ("createPiRouterClient", 2, 3, pi::create),
        ],
    )?
    .raw())
}
