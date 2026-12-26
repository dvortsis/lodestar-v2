//! The companions crate's log events (architecture §12.1). Nothing here
//! carries a credential, a URL you entered or text a companion sent; later
//! CMP slices add their events below, one per line-edit.

lodestar_log::catalogue! {
    "lodestar-companions";
    /// The compiled-in catalogue didn't validate, so companion installs
    /// are off for this run. `rule` is the broken rule's code. Declared
    /// here with the crate; CMP-0's catalogue loader emits it.
    CATALOGUE_INVALID {
        id: "companions.catalogue_invalid",
        component: Companions,
        level: Error,
        required: true,
        message: "The companion catalogue is invalid; companion installs are off",
        fields: { rule: Label },
    }
    /// One setting a configuration plan listed was written to a companion
    /// through its API (CMP-8b). `setting` is the setting's name; its value
    /// is never logged.
    CONFIG_APPLIED {
        id: "companions.config_applied",
        component: Companions,
        level: Info,
        message: "A companion setting was configured",
        fields: { companion: Label, setting: Label },
    }
    /// Configuring a companion stopped at a step (CMP-8b). `setting` names
    /// the step (`plan`, a setting's name, `lodestar.settings`); `reason` is
    /// the code's own word for the failure, never the companion's answer.
    CONFIG_FAILED {
        id: "companions.config_failed",
        component: Companions,
        level: Warn,
        message: "Configuring a companion failed",
        fields: { companion: Label, setting: Label, reason: Label },
    }
    /// A configured companion was handed to Lodestar's own settings
    /// (CMP-8b): `entry` is `download_client` or `indexer_manager`.
    CONFIG_HANDED_OVER {
        id: "companions.config_handed_over",
        component: Companions,
        level: Info,
        message: "A configured companion was added to Lodestar's settings",
        fields: { companion: Label, entry: Label },
    }
    /// A companion was installed or updated and passed health (CMP-5).
    INSTALLED {
        id: "companions.installed",
        component: Companions,
        level: Info,
        message: "A companion was installed",
        fields: { companion: Label, version: Label },
    }
    /// Installing, updating or starting a companion stopped at a step; what
    /// an install or update had done was undone (CMP-5). `step` names the step (`fetch`,
    /// `stage`, `health`, …, or `leftover` for a folder left to sweep);
    /// `reason` is the step's own code.
    INSTALL_FAILED {
        id: "companions.install_failed",
        component: Companions,
        level: Warn,
        message: "Installing a companion failed",
        fields: { companion: Label, version: Label, step: Label, reason: Label },
    }
    /// A companion was started and never passed its health check, or the
    /// supervisor gave up on starting it again. `reason`:
    /// it didn't answer (`start_no_answer`), it ended by itself
    /// (`start_ended`, with `exit`: its code, or 128 + the signal; 0
    /// otherwise), or the supervisor's code for a start that wasn't made
    /// (`launcher_landlock`, say).
    /// What it printed isn't logged: a program's words can hold anything.
    START_FAILED {
        id: "companions.start_failed",
        component: Companions,
        level: Warn,
        message: "A companion didn't start",
        fields: { companion: Label, reason: Label, exit: Label },
    }
    /// A failed update was rolled back: the previous version runs again
    /// (CMP-5).
    ROLLED_BACK {
        id: "companions.rolled_back",
        component: Companions,
        level: Warn,
        message: "A companion update was rolled back",
        fields: { companion: Label },
    }
    /// A companion was uninstalled: its folder and credentials are gone
    /// (CMP-5).
    REMOVED {
        id: "companions.removed",
        component: Companions,
        level: Info,
        message: "A companion was removed",
        fields: { companion: Label },
    }
    /// At start-up, an install, update or removal a crash interrupted was
    /// finished or undone (CMP-5). `step` is the last step it had done.
    RECOVERED {
        id: "companions.recovered",
        component: Companions,
        level: Warn,
        message: "An interrupted companion change was finished or undone",
        fields: { companion: Label, step: Label },
    }
    /// A companion wasn't started because the sandbox on this computer is
    /// now below the level its install was confirmed at
    /// (X-companion-sandbox-start). `confirmed` is that level (`full`,
    /// `partial`, `none`, or `unreadable` for a record that can't be
    /// read); `now` is the level this computer gives. It stays stopped
    /// until you accept the lower level.
    SANDBOX_DROPPED {
        id: "companions.sandbox_dropped",
        component: Companions,
        level: Warn,
        message: "A companion wasn't started: its sandbox level dropped",
        fields: { companion: Label, confirmed: Label, now: Label },
    }
    /// A companion didn't stop cleanly within the supervisor's wait; it
    /// isn't started again until it has (X-sec-S6-17).
    STOP_INCOMPLETE {
        id: "companions.stop_incomplete",
        component: Companions,
        level: Warn,
        message: "A companion didn't stop cleanly",
        fields: { companion: Label },
    }
}
