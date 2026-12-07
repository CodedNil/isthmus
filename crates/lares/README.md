# Lares

## Source layout

- `src/floor_plan.rs` is the shared room geometry. `src/home/` adds furnishings, fixtures, and sensor positions for the client.
- `src/net/server/` runs the Home Assistant and Lares socket bridges; `src/net/server/data.rs` decodes device and recorder state. `src/net/radar.rs` produces calibrated map tracks with coverage status. The room policy and HA command adapter live in `src/net/lighting/`.
- `src/app/` owns input, overlays, and platform lifecycles. `src/render/` owns render geometry, materials, lighting, and drawing.

## Server lighting

The optional controller uses the calibrated positions already drawn on the Lares plan. Headless Lares and the renderer share the same room outline data. Shelly occupancy zones are not consulted. The controller manages Hall, Kitchen, both Lounge groups, and Bedroom (including its ensuite, excluding the bed footprint). Other lights remain manual.

Auto lights ship **off by default**. Before enabling them:

1. Ensure Lares sees valid position updates from the three radars and can resolve all five HA light groups. The desk side keeps `light.lounge_left_downlights`, the HA composite that includes the Zigbee group and its extra fixture; if the installation names a group differently, set `LARES_LIGHT_MAP` (JSON, keyed by Lares's logical `light.*_downlights` IDs).
2. Use a Home Assistant access token permitted to subscribe to `call_service` events (typically an admin token). Without that subscription the server keeps its bridge and manual UI but won't issue automatic light commands.
3. At cutover, turn off the old **Room Presence Lights** and **Room Light Manual Overrides** automations together; leave the remotes and light groups intact. Set `LARES_AUTO_LIGHTS=1` in the server environment or `services.lares.environmentFile`, then restart Lares. To roll back, remove the setting and restart Lares before re-enabling the two old automations.

`LARES_RADAR_KITCHEN_ADDR`, `LARES_RADAR_LOUNGE_ADDR`, and `LARES_RADAR_BEDROOM_ADDR` can override the configured radar addresses (host:port, process environment). They do not change the plan's calibration.

### Behavior

- At least two fresh position reports with 350 ms of continuous presence confirm arrival. Five seconds of confirmed vacancy permit an automatic switch-off and a single retry if needed. On entry, known bulbs that didn’t reach the preset get one targeted retry. Disconnects, tracking errors, and stale positions are unknown, not vacancy. A radar that hasn't sent any position or explicit no-track reports cannot confirm vacancy yet.
- Hall and Kitchen select brightness from their UK local-time ramps. Hall uses blue if the morning rain cue applies; a missing or stale forecast uses normal white. Bedroom has a low, warm overnight preset and otherwise turns on only after dark. Lounge uses either sunset state or its illuminance reading for the dark gate. The entry preset is not reapplied when changing brightness manually mid-visit.
- The Lares UI and external HA light service actions set overrides, including an ON or OFF that doesn't change current state. Confirmed state changes on the selected group also cover direct physical controls or scenes. Existing remote-to-light bindings stay in HA; a remote must already act on the correct group. Lares does not automatically pair or assign unused remote buttons.
- Manual OFF holds until ten continuous minutes of confirmed vacancy. Manual ON or dimming holds the room for an hour; after that, the group turns off only when vacancy is confirmed. The overrides survive a Home Assistant reconnect, not a Lares process restart. On fresh process startup Lares doesn't claim or turn off lights it finds already lit.

To verify the transport and policy without talking to real devices:

```sh
cargo test --locked -p lares --no-default-features --features server
```
