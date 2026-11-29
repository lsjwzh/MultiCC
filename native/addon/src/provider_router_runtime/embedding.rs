//! Construct paths without touching CPR_HOME or creating directories.
use super::*;
pub(super) fn paths<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let path = ports.get(c"path")?;
    let data = options.get(c"dataRoot")?;
    let codex = options.get(c"codexHomesDir")?;
    for value in [data, codex] {
        if !call(path, c"isAbsolute", &[string(or(value, text(path, "")?)?)?])?.truthy()? {
            let error = error_value(
                path,
                "absolute MultiCC dataRoot and codexHomesDir are required",
            )?;
            error.set(c"code", text(path, "CPR_HOST_PATHS_REQUIRED")?)?;
            return Err(error.throw_error());
        }
    }
    let join = |parent, suffix| call(path, c"join", &[parent, text(path, suffix)?]);
    let home = join(data, ".provider-router-host")?;
    let config = join(home, "config")?;
    let data = join(home, "data")?;
    let run = join(home, "run")?;
    let logs = join(home, "logs")?;
    let switch = join(home, "ccswitch")?;
    let direct = join(home, "direct-cli-config")?;
    let paths = fields(
        ports,
        &[
            ("home", home),
            ("configDir", config),
            ("dataDir", data),
            ("runDir", run),
            ("logsDir", logs),
            ("ccSwitchDir", switch),
            ("ccSwitchStateFile", join(switch, "state.json")?),
            ("ccSwitchSnapshotsDir", join(switch, "snapshots")?),
            ("ccSwitchAuditFile", join(switch, "audit.jsonl")?),
            ("directCliConfigDir", direct),
            ("directCliConfigSnapshotsDir", join(direct, "snapshots")?),
            ("directCliConfigStateDir", join(direct, "state")?),
            ("backupsDir", join(home, "backups")?),
            ("capturesDir", join(home, "captures")?),
            ("codexHomesDir", codex),
            ("settingsFile", join(config, "settings.json")?),
            ("providersFile", join(data, "providers.json")?),
            ("routeProfilesFile", join(data, "route-profiles.json")?),
            ("usageDir", join(data, "usage")?),
            ("usagePolicyFile", join(config, "usage-policy.json")?),
            ("servicePidFile", join(run, "cpr.pid")?),
            ("serviceStateFile", join(run, "service.json")?),
            ("serviceHealthFile", join(run, "health.json")?),
            ("serviceLogFile", join(logs, "service.log")?),
            ("adminTokenFile", join(run, "admin-token")?),
            ("legacyProvidersFile", join(home, "providers.json")?),
        ],
    )?;
    freeze(fields(
        ports,
        &[("cprPaths", freeze(paths)?), ("codexHomesDir", codex)],
    )?)
}
