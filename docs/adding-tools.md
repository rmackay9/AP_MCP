# Adding a tool

This guide shows how to add a tool to AP_MCP. It walks through two cases:

1. [A tool built from existing pieces](#example-1-a-tool-built-from-existing-pieces), using
   `arm_and_takeoff`, which is already in the server.
2. [A new tool written from scratch](#example-2-a-new-tool-written-from-scratch), using a
   `reboot` tool. This one is not part of the server; it is a worked example of every step.

Read the [Development](../README.md#development) section of the README first for the crate
layout and the checks CI runs.

## How a tool works

In the code a tool is called a *skill*: a type that implements the `Skill` trait in
[`crates/ap_mcp_core/src/skill.rs`](../crates/ap_mcp_core/src/skill.rs). A skill has:

| Part | What it is |
|---|---|
| `Args` | A struct of its arguments. The tool's input schema is generated from it |
| `info()` | Its name, its description, its `SafetyClass` and the `Capability` it needs |
| `run()` | What it does, given a `SkillContext` (the backend, the safety settings, how long to wait) |

A call goes through three layers. Each one only knows about the layer below it:

| Layer | Crate | Job |
|---|---|---|
| Tool | `ap_mcp` | Checks the request, calls the backend, waits for the vehicle, writes the result |
| Backend trait | `ap_mcp_core` | `VehicleBackend`: what any vehicle connection can do, with no MAVLink in it |
| MAVLink | `ap_mcp_mavlink` | Turns a backend call into MAVLink messages and waits for the acknowledgement |

So the first question for a new tool is: **can the backend already do what I need?**

- If it can, the tool only needs code in `ap_mcp`. That is example 1.
- If it cannot, add a backend method first, then the MAVLink code, then the tool. That is
  example 2.

## Decide before you write code

| Question | Where it goes |
|---|---|
| What can the tool change? | `SafetyClass`: `Read`, `Connect`, `Deescalate` (makes the vehicle safer), `Actuate` (moves the vehicle or something on it) or `Configure` (changes stored settings) |
| What must the backend support? | `Capability`, for example `Command` or `ParamRead` |
| Which arguments does it take? | An `Args` struct. Reuse `VehicleArgs` when only `system_id` is needed |

The class decides which profiles offer the tool and how the host is told about it. In the
`readonly` profile only `Read` and `Connect` tools are offered. `Actuate` and `Configure` tools
are marked destructive, so a host may ask the user before calling them. `Deescalate` tools
are never marked destructive, so stopping or landing is never held up by a question.

## Example 1: a tool built from existing pieces

`arm_and_takeoff` switches a Copter to GUIDED, arms it and climbs. The backend already has
`set_mode`, `set_armed` and `takeoff`, and helpers that call them and wait for the vehicle are
already in two files:

- [`skills/flight.rs`](../crates/ap_mcp/src/skills/flight.rs): helpers private to that file.
- [`skills/common.rs`](../crates/ap_mcp/src/skills/common.rs): helpers any skill module can use.

| Helper | Where | What it does |
|---|---|---|
| `change_mode` | `flight.rs` | Sets a mode and waits until the vehicle reports it |
| `arm` | `flight.rs` | Arms and waits until the vehicle reports it |
| `climb` | `flight.rs` | Starts a take-off and waits until the height is reached |
| `require_copter` | `flight.rs` | Refuses when the vehicle is not a Copter |
| `require_live` | `common.rs` | Refuses when the vehicle's link is stale |
| `refused` | `common.rs` | Builds the error for a request the tool will not carry out |
| `outcome` | `common.rs` | Writes the result: a headline plus the state measured afterwards |

So the tool is only a skill that puts them together. No backend change is needed.

### Step 1: write the skill

The arguments are shared with `takeoff`. Mark every `Args` struct
`#[serde(deny_unknown_fields)]` so a misspelt argument is refused, and give every field a doc
comment, which becomes its description in the schema:

```rust
/// Arguments for [`Takeoff`] and [`ArmAndTakeoff`].
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeoffArgs {
    /// Height to climb to, in metres above the take-off point.
    pub altitude_m: f32,
    /// MAVLink system ID of the vehicle. Leave out when only one is connected.
    pub system_id: Option<u8>,
}
```

`unit_skill!` declares a skill that holds no data and gives it its tool name. The skill
checks first, then acts, and leaves out steps that are already done:

```rust
unit_skill! {
    /// Switches to GUIDED, arms and takes off.
    ArmAndTakeoff = "arm_and_takeoff"
}

#[async_trait]
impl Skill for ArmAndTakeoff {
    type Args = TakeoffArgs;

    fn info(&self) -> SkillInfo {
        SkillInfo {
            name: Self::NAME,
            description: "Switch a Copter to GUIDED, arm it and take off straight up to a \
                height in metres above the take-off point. ...",
            class: SafetyClass::Actuate,
            capability: Capability::Command,
        }
    }

    async fn run(&self, ctx: &SkillContext, args: TakeoffArgs) -> Result<SkillOutput, SkillError> {
        ctx.safety.check_altitude(Self::NAME, args.altitude_m)?;
        let state = ctx.backend.state(args.system_id).await?;
        require_copter(Self::NAME, &state)?;
        if state.flying {
            return Err(refused(Self::NAME, "the vehicle is already flying"));
        }
        require_live(Self::NAME, &state)?;
        if state.mode != GUIDED {
            change_mode(ctx, args.system_id, GUIDED).await?;
        }
        if !state.armed {
            arm(ctx, args.system_id).await?;
        }
        climb(ctx, Self::NAME, args.system_id, args.altitude_m).await
    }
}
```

Points to copy:

- Check the server's limits (`ctx.safety.check_altitude`, `check_speed`, ...) before sending
  anything, so a refused request leaves the vehicle untouched.
- Read the state and refuse what the vehicle would ignore or what would be unsafe.
- Wait for the vehicle to report the change, then return the state it reports. Never report
  what was asked for as if it had happened.

### Step 2: register it

In [`skills/mod.rs`](../crates/ap_mcp/src/skills/mod.rs), export the type and register it in
`builtin_registry`:

```rust
pub use flight::{Arm, ArmAndTakeoff, /* ... */};

registry.register(ArmAndTakeoff)?;
```

### Step 3: test it

Skills are tested against `FakeBackend`. Its `actions()` lists, in order, every call that changed
something, such as `set_mode` or `takeoff`. Calls that only read, such as `state` or
`get_parameter`, are not recorded, so a test of a `Read` tool checks what the tool returned
instead. `fly` calls a tool in the flight profile with every optional restriction switched on:

```rust
#[tokio::test]
async fn arm_and_takeoff_goes_guided_arms_and_climbs() {
    let b = FakeBackend::new();
    let out = fly(&b, "arm_and_takeoff", json!({"altitude_m": 5}))
        .await
        .unwrap();
    assert_eq!(
        b.actions(),
        vec!["set_mode GUIDED", "set_armed true", "takeoff 5"]
    );
    assert!(
        out.summary
            .starts_with("Took off to 5 m. Now: Copter, GUIDED, armed")
    );
}
```

Also test that a refused request sends nothing, for example
`a_takeoff_above_the_limit_is_refused_before_anything_is_sent`.

### Step 4: update the counts and the README

A new tool changes the number of tools, which three places check:

- `the_flight_profile_adds_the_tools_that_fly_and_configure` in `skills/mod.rs`.
- `the_flight_profile_marks_the_tools_a_host_should_ask_about` in
  `crates/ap_mcp/tests/mcp_stdio.rs`.
- "The server offers N tools" in the README. Add the tool to the matching table in
  [What it can do](../README.md#what-it-can-do) as well.

A `Read` tool also changes the list in
`the_read_only_profile_offers_only_tools_that_cannot_change_a_vehicle` and the count in
`the_read_only_profile_lists_only_tools_that_cannot_change_a_vehicle`.

## Example 2: a new tool written from scratch

A `reboot` tool restarts the autopilot, for example after changing a parameter that only takes
effect on start-up. MAVLink does this with `MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN`, and the backend
has no method for it yet, so all three layers change.

### Step 1: add the method to the backend trait

In [`crates/ap_mcp_core/src/backend.rs`](../crates/ap_mcp_core/src/backend.rs), add a method to
the `VehicleBackend` trait. Keep it about what to do, not how: no MAVLink types here.

```rust
/// Restarts the autopilot. The vehicle may drop off the link while it starts again.
async fn reboot(&self, vehicle: VehicleSelector) -> Result<(), BackendError>;
```

If the tool needs something no existing `Capability` covers, add a variant to `Capability` in
the same file. A tool is only offered when the backend lists its capability, so also add the
variant to:

- `CAPABILITIES` in [`crates/ap_mcp_mavlink/src/backend.rs`](../crates/ap_mcp_mavlink/src/backend.rs).
- `FakeBackend::new` in [`crates/ap_mcp_core/src/fake.rs`](../crates/ap_mcp_core/src/fake.rs).
- `ALL` in the tests of [`crates/ap_mcp/src/skills/mod.rs`](../crates/ap_mcp/src/skills/mod.rs).

A reboot is a command, so `Capability::Command` is enough here.

### Step 2: implement it in the fake backend

Every backend must implement the new method, and that includes `FakeBackend` in
[`crates/ap_mcp_core/src/fake.rs`](../crates/ap_mcp_core/src/fake.rs). Add it to the
`impl VehicleBackend for FakeBackend` block. A reboot changes the vehicle, so record it in
`actions` for tests to check:

```rust
async fn reboot(&self, vehicle: VehicleSelector) -> Result<(), BackendError> {
    self.vehicle(vehicle)?.actions.push("reboot".to_owned());
    Ok(())
}
```

### Step 3: send the MAVLink command

In [`crates/ap_mcp_mavlink/src/command.rs`](../crates/ap_mcp_mavlink/src/command.rs),
`Target::command` sends a `COMMAND_LONG`, waits for its `COMMAND_ACK` and turns a refusal into
an error that carries what the vehicle said. Use it, and name the parameter value with a
constant. Put the constant at the top of `command.rs`, with the other constants:

```rust
/// `MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN` param 1: reboot the autopilot.
const REBOOT_AUTOPILOT: f32 = 1.0;
```

Put the method inside the existing `impl Target` block in the same file:

```rust
/// Restarts the autopilot with `MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN`.
pub(crate) async fn reboot(&self) -> Result<(), BackendError> {
    let params = [REBOOT_AUTOPILOT, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    // Sent once: a repeat could reach the vehicle after it has restarted.
    self.command(
        "rebooting",
        ap::MavCmd::MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN,
        params,
        Repeat::Never,
    )
    .await
}
```

Do not add them at the end of the file: that is after the `tests` module, and clippy refuses
items there (`items_after_test_module`).

`Repeat` says whether the command may be sent again when no acknowledgement arrives. Use
`Repeat::Harmless` when doing it twice changes nothing, such as arming or a mode change, and
`Repeat::Never` when it would act twice.

Then implement the trait method in
[`crates/ap_mcp_mavlink/src/backend.rs`](../crates/ap_mcp_mavlink/src/backend.rs), in the
`impl VehicleBackend for MavlinkBackend` block. Use
`resolve_for_change` for anything that changes the vehicle: it refuses real hardware when the
server runs with `--simulators-only`. Use `resolve` only for reads.

```rust
async fn reboot(&self, vehicle: VehicleSelector) -> Result<(), BackendError> {
    self.resolve_for_change(vehicle).await?.reboot().await
}
```

### Step 4: write the skill

Put the skill in the module under `crates/ap_mcp/src/skills/` that fits it, next to similar
tools, and above that module's `tests` module. A reboot commands the vehicle, so it goes in
[`skills/flight.rs`](../crates/ap_mcp/src/skills/flight.rs). It refuses while armed, because a
restart in flight would drop the vehicle:

```rust
unit_skill! {
    /// Restarts the autopilot.
    Reboot = "reboot"
}

#[async_trait]
impl Skill for Reboot {
    type Args = VehicleArgs;

    fn info(&self) -> SkillInfo {
        SkillInfo {
            name: Self::NAME,
            description: "Restart the vehicle's autopilot, for example after changing a \
                parameter that only takes effect on start-up. Refused while the vehicle is \
                armed. The vehicle may drop off the link for a few seconds; use wait_until \
                or get_vehicle_state to see it come back.",
            class: SafetyClass::Actuate,
            capability: Capability::Command,
        }
    }

    async fn run(&self, ctx: &SkillContext, args: VehicleArgs) -> Result<SkillOutput, SkillError> {
        let state = ctx.backend.state(args.system_id).await?;
        require_live(Self::NAME, &state)?;
        if state.armed {
            return Err(refused(Self::NAME, "the vehicle is armed; disarm it first"));
        }
        ctx.backend.reboot(args.system_id).await?;
        Ok(SkillOutput {
            summary: "Reboot accepted. The vehicle is restarting and may be off the link \
                for a few seconds"
                .to_owned(),
            data: serde_json::json!({ "rebooting": true }),
            images: Vec::new(),
        })
    }
}
```

Most tools that change the vehicle end with `outcome`, which reports the state measured
afterwards. A reboot does not, because the state read just after it is the state from before the
restart. The summary says what is known: the vehicle accepted the command.

Then register it as in [example 1, step 2](#step-2-register-it).

### Step 5: test it

Add unit tests to the `tests` module at the end of `flight.rs`, which already has the `fly`,
`hovering` and `refusal` helpers. They run against `FakeBackend`:

```rust
#[tokio::test]
async fn reboot_is_sent_to_a_disarmed_vehicle() {
    let b = FakeBackend::new();
    let out = fly(&b, "reboot", json!({})).await.unwrap();
    assert_eq!(b.actions(), vec!["reboot"]);
    assert!(
        out.summary.starts_with("Reboot accepted"),
        "{}",
        out.summary
    );
}

#[tokio::test]
async fn reboot_is_refused_while_armed() {
    let b = hovering();
    let text = refusal(fly(&b, "reboot", json!({})).await);
    assert!(text.contains("armed"), "{text}");
    assert!(b.actions().is_empty());
}
```

Update the tool counts and the README as in
[example 1, step 4](#step-4-update-the-counts-and-the-readme).

For a new MAVLink command, also add a test in
[`crates/ap_mcp_mavlink/tests/loopback.rs`](../crates/ap_mcp_mavlink/tests/loopback.rs). It runs
the backend against a pretend vehicle over UDP and checks the exact command that was sent. It runs
with a plain `cargo test`, which skips the SITL tests:

```rust
#[tokio::test(flavor = "multi_thread")]
async fn a_reboot_asks_the_autopilot_to_restart() {
    let port = free_udp_port();
    let (backend, vehicle) = connected(options(port), port, SIMULATOR).await;
    backend.reboot(None).await.unwrap();
    let sent: Vec<(ap::MavCmd, f32)> = vehicle
        .commands()
        .iter()
        .map(|c| (c.command, c.param1))
        .collect();
    assert_eq!(
        sent,
        vec![(ap::MavCmd::MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN, 1.0)]
    );
}
```

Then add a test in [`crates/ap_mcp/tests/sitl.rs`](../crates/ap_mcp/tests/sitl.rs). It runs
against ArduCopter SITL and shows the real vehicle accepts the command:

```rust
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ArduCopter SITL"]
async fn a_disarmed_copter_accepts_a_reboot() {
    let sitl = Sitl::start("reboot");
    let client = connect_with(sitl.backend(), flight()).await;
    state_where(&client, "attitude", BOOT, |s| !s["attitude"].is_null()).await;
    let result = call(&client, "reboot", json!({})).await;
    assert_ne!(result.is_error, Some(true), "{}", text(&result));
    assert!(
        text(&result).starts_with("Reboot accepted"),
        "{}",
        text(&result)
    );
}
```

`connect` gives the read-only profile, so use `connect_with(..., flight())` for a tool that
changes the vehicle. The test checks that the vehicle accepted the command, not that it
restarted: SITL is stopped as soon as the test ends.

## Writing the description

The description is the only thing the model reads when it chooses a tool. Write it for that
reader:

- Say what the tool does and what it needs first, for example "The Copter must already be armed
  and in GUIDED".
- Say what it refuses and why, so the model can explain a refusal to the user.
- Name the tool to use instead when there is one, for example "use arm_and_takeoff to fly".
- Give units in argument names and descriptions: `altitude_m`, `speed_m_s`.
- Break long strings with `\` at the end of the line. A test fails if a description contains two
  spaces in a row, which is what a lost line break leaves behind.

## Checklist

- [ ] The skill has the right `SafetyClass` and `Capability`.
- [ ] `Args` uses `#[serde(deny_unknown_fields)]`, every field has a doc comment, and it has a
      `system_id`.
- [ ] Limits and refusals are checked before anything is sent.
- [ ] The result reports what the vehicle did, not what was asked.
- [ ] A new backend method is implemented in both `MavlinkBackend` and `FakeBackend`.
- [ ] A new `Capability` is also listed in `CAPABILITIES`, `FakeBackend::new` and the `ALL` of
      the `skills/mod.rs` tests.
- [ ] New code sits above the file's `tests` module, not at the end of the file.
- [ ] Unit tests cover success and refusal; a new MAVLink command has a loopback test and a SITL
      test.
- [ ] The tool counts in `skills/mod.rs`, `tests/mcp_stdio.rs` and the README are updated, and
      the README table lists the tool.
- [ ] The checks in the README's [Development](../README.md#development) section pass.

Commit each crate on its own, prefixed with the part changed, for example:

```
ap_mcp_core: add reboot to the backend trait
ap_mcp_mavlink: send MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN
ap_mcp: add the reboot tool
README: list the reboot tool
```
