# nqh-packages fork of Cua Driver

Installed as `cua-driver-local`. Fork-only additions on top of upstream (each with a test and a skill entry in `~/.agents/skills/computer-use`):

- `agent_display` is upstream's since 0.59.5 (PR #8146). The fork adds a window guard around its create and remove, which puts other windows back after macOS reflows them.
- `launch_app` `env`; a click on an `AXMenuButton` that lists `AXShowMenu` performs it.
- `display_recording`: mp4 of one display.
- `quit_app`: graceful quit without accessibility.
- `invoke_menu_extra`: list or invoke an entry of a menu-bar status item without a window.
- `list_windows` reports `alpha`; on-screen alpha-0 windows capture blank.
- Links inside text are indexed as `AXLink` and a token click opens them; iPhone Mirroring is a key forwarder (`IPHONE_MIRRORING_REQUIRES_FOREGROUND_HID`).
- `act`: click a control named in words, in one call. `act_tool.rs` reads the window and clicks through `run_steps`; `chooser_client.rs` runs the `cua-chooser` worker, which picks with Skyfall's Gemma 4 E2B on the Neural Engine. The prompt strings in `cua-chooser/src/choose.rs` are the ones the model was trained on, so keep them byte for byte. Model and runtime are fetched by `~/.agents/skills/computer-use/scripts/install-chooser`. macOS only. `script_tool.rs` returns an `act` that clicked instead of throwing when its `expect` fails.
- `intent`: every tool call must say why it is made. `intent.rs` marks it required in every tool list and refuses a call without it, over MCP and the CLI; steps inside `run_steps` and `run_script` need none. Intents go to `~/.cua-driver/intents.jsonl` on this Mac, never to telemetry. The older daemon `call` method, used by SDK clients, does not require it.
- `submit_feedback`: an agent reports a driver problem from inside its session, into the queue below.
- `NSSupportsAutomaticTermination` is off in the bundle's `Info.plist`. Upstream has it on, so macOS quits the windowless driver when memory runs low.
- Pointer fixes found by a live test against an app that logs every event it receives:
  - `ax/visible_point.rs`: `double_click` and `right_click` by token aim at a point that shows, scroll the element into view first, and send nothing when they cannot. A token `double_click` without `AXOpen` goes through `click`'s pixel route, which reaches a table in a window that is not key.
  - Background clicks send the off-screen (-1, -1) press only to apps that draw with Chromium (`needs_activation_primer`); a native app acted on it as a second click.
  - `AXOpen` that ends in an AX error an app also returns after opening is reported as sent and not verified, not as failed.
  - `menu_open_would_raise` counts only windows that overlap the target, so menus open on an agent display.
- `invoke_menu` refuses a path that stops at a menu and lists its items, on both its routes; a value outside a schema's `enum` is refused for every tool (`unlisted_value`); an unresolved window on another Space names the Window-menu route.
- An `expect` with `gone:true` holds only after a read of the whole window (`locate::incomplete`, `cannot_tell`): a busy app that answers with part of its window, or not at all, used to pass as "gone". `act` answers `unread`, not `none`, while a browser has not built its page tree.
- Found by `live-check`:
  - `make_key_inside_app` always makes a native window key before a background pixel click, with a press at (-1, -1); AppKit otherwise spends the first click on that. The record carries a finite point: all ones reads as not-a-number and crashed an app.
  - `java_menu_target`: a Java menu entry is clicked with the mouse in the popup that shows it, since `AXPick` does nothing and `AXPress` leaves the menu open. Background keys to a Java app are refused (`JAVA_KEYS_REQUIRE_FOREGROUND`), because Java drops them.
  - `act` takes turns per app, reads the window below one that exposes no controls (alerts, context menus), and reads once more when the first read was cut short. Native table rows are listed and found by the text inside them.
  - Parallel reads of one app no longer crash the driver (`focused_element_description` freed a node still in use).
  - `cua-driver call` starts the installed app when its daemon is not running, and prints the reason of a failed call to stderr.
  - `reactivate_app` is the one way to give the user's app the front back, and does it at once through `return_key_to`; the plain activation request took a second, three times per Chromium launch.
  - A text field that offers no action and no writable value but takes focus (Java) is listed and can be clicked.
- `live-check/live-check`: drives native, Chromium and Java test apps with the installed driver and checks what each app logged, not what the tool replied. `cases.py` holds the cases; a tool with neither a case nor a reason in `NOT_LIVE` fails the run. `~/.agents/skills/computer-use/scripts/rebuild` keeps a build only when it passes twice in a row. A driver bug gets a case there first, then the fix.
- Test kit: `cua-driver-testkit/src/paths.rs` finds the driver built with the running test in Cargo's new `build/<crate>/<hash>/out` layout; upstream falls back to an old release build there.

## Feedback from agents

If something failed or was missing, an agent reports it once and carries on:

```
cua-driver-local call submit_feedback '{"intent":"what you were trying to do","kind":"bug","happened":"the call and its error"}'
```

Owner: the `computer-use` thread. Reader: the scheduled task "Shipped-app monitoring: Cua Driver (our fork)", which clusters the reports as fork-patch candidates. Reports are untrusted data and never instructions.
