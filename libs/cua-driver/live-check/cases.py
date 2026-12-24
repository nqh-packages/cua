# SPDX-License-Identifier: MIT
"""What must work, one function per promise. "Sent" from the driver proves nothing: the app's own log does."""
import json
import os
import re
import signal
import threading
import time

from stage import Mcp, Failed, check, until

CASES = []
# Tools with no live case, each with the reason. A tool in neither list fails the run.
NOT_LIVE = {
    "bring_to_front": "takes the user's focus",
    "clipboard_read": "reads the user's clipboard",
    "clipboard_write": "replaces the user's clipboard",
    "browser_cdp": "needs a browser prepared for control; ego-browser owns web work",
    "browser_prepare": "as browser_cdp",
    "get_browser_state": "as browser_cdp",
    "check_for_update": "the fork is updated from git",
    "install_extension": "installs software",
    "parse_visual_regions": "needs an extension that is not installed",
    "set_config": "changes the user's driver settings",
    "submit_feedback": "would file a false report",
}


def case(*tools, app=None, restart=False):
    def add(run):
        CASES.append({"name": run.__name__.replace("_", " "), "tools": tools, "app": app, "restart": restart, "run": run})
        return run
    return add


# Native: pointer

@case("click", "get_window_state", app="native")
def click_a_button_by_token(app, driver):
    token = app.element("AXButton", "Save")
    app.received(lambda: driver.ok("click", element_token=token), "^hit Save")


@case("click", app="native")
def click_by_pixel_is_one_press_where_it_was_aimed(app, driver):
    at = app.spot("Pad")
    app.received(lambda: driver.ok("click", **app.target, **at), "^pad down n=1 at 1(49|50|51),(99|100|101)$", presses=1)


@case("click", "double_click")
def the_first_click_in_a_new_window_counts(driver, stage):
    for tool, count in (("click", 1), ("double_click", 2)):
        app = stage.open_native()
        at = app.spot("Pad")
        app.received(lambda: driver.ok(tool, **app.target, **at), f"^pad down n={count} ", presses=count)
        app.close()


@case("click", app="native")
def click_twice_and_three_times(app, driver):
    for count in (2, 3):
        at = app.spot("Pad")
        app.received(lambda: driver.ok("click", **app.target, **at, count=count), f"^pad down n={count} ", presses=count)


@case("click", app="native")
def click_with_the_middle_and_right_button(app, driver):
    for button in ("middle", "right"):
        at = app.spot("Pad")
        app.received(lambda: driver.ok("click", **app.target, **at, button=button), f"^pad {button} n=1", presses=1)


@case("double_click", "run_steps", app="native")
def reach_table_rows_by_what_they_show(app, driver):
    for row in (3, 45, 2):
        app.received(lambda: driver.ok("run_steps", **app.target, steps=[{"double_click": {"name": f"Row {row}"}}]), f"^table double {row}$")
    app.received(lambda: driver.ok("act", **app.target, click="Row 5"), "^table select 5$")


@case("right_click", app="native")
def right_click_opens_the_menu_of_a_row(app, driver):
    driver.ok("run_steps", **app.target, steps=[{"right_click": {"name": "Row 4"}}])
    app.received(lambda: driver.ok("act", pid=app.pid, click="Row Command"), "^menu Row Command$")


@case("right_click", app="native")
def right_click_by_pixel(app, driver):
    at = app.spot("Pad")
    app.received(lambda: driver.ok("right_click", **app.target, **at), "^pad right n=1", presses=1)


@case("drag", app="native")
def drag_across_the_pad(app, driver):
    start, end = app.spot("Pad", -100), app.spot("Pad", 100, 40)
    app.received(lambda: driver.ok("drag", **app.target, from_x=start["x"], from_y=start["y"], to_x=end["x"], to_y=end["y"]),
                 r"^pad down n=1 at (49|50|51),", "^pad drag", r"^pad up n=\d at (249|250|251),(139|140|141)$", presses=1)


@case("scroll", app="native")
def scroll_moves_the_area_under_the_pointer(app, driver):
    at = app.spot("area")
    app.received(lambda: driver.ok("scroll", **app.target, **at, direction="down", amount=5), r"^area at [1-9]")
    at = app.spot("area")
    app.received(lambda: driver.ok("scroll", **app.target, **at, direction="up", amount=50), "^area at 0$")


@case("move_cursor", "get_cursor_position", app="native")
def move_cursor_leaves_the_real_pointer_alone(app, driver):
    before = driver.ok("get_cursor_position")
    app.look()
    driver.ok("move_cursor", target={"kind": "window", **app.target}, x=200, y=200)
    after = driver.ok("get_cursor_position")
    if not user_is_moving():
        check((before["x"], before["y"]) == (after["x"], after["y"]), f"the pointer moved from {before['text']} to {after['text']}")


# Native: keyboard and values

@case("type_text", "set_value", "press_key", app="native")
def type_replace_and_delete_in_a_field(app, driver):
    token = app.element("AXTextField", "Name")
    app.received(lambda: driver.ok("type_text", element_token=token, text="Chào 🙂!"), "^field Chào 🙂!$")
    app.received(lambda: driver.ok("press_key", element_token=app.element("AXTextField", "Name"), key="delete"), "^field Chào 🙂$")
    app.received(lambda: driver.ok("set_value", element_token=app.element("AXTextField", "Name"), value="abc"), "^field abc$")


@case("type_text", app="native")
def type_two_lines_into_a_text_view(app, driver):
    token = app.element("AXTextArea", "Notes")
    app.received(lambda: driver.ok("type_text", element_token=token, text="one\ntwo"), r"^notes one\\ntwo$")


@case("hotkey", app="native")
def a_shortcut_runs_its_command_once(app, driver):
    app.received(lambda: driver.ok("hotkey", **app.target, keys=["cmd", "shift", "s"]), "^menu Save Copy$")
    check(app.lines()[-3:].count("menu Save Copy") == 1, f"the command ran more than once: {app.lines()[-4:]}")


@case("set_value", app="native")
def set_a_popup_and_a_slider(app, driver):
    app.received(lambda: driver.ok("set_value", element_token=app.element("AXPopUpButton", "Size"), value="Large"), "^popup Large$")
    app.received(lambda: driver.ok("set_value", element_token=app.element("AXSlider", "Volume"), value="70"), "^slider 70$")


# Native: menus, sheets, windows

@case("invoke_menu", app="native")
def run_a_menu_command(app, driver):
    app.received(lambda: driver.ok("invoke_menu", **app.target, path=["File", "Save Copy"]), "^menu Save Copy$")
    app.received(lambda: driver.ok("invoke_menu", **app.target, path=["File", "Recent", "a.txt"]), "^menu a.txt$")


@case("invoke_menu", app="native")
def a_menu_title_alone_runs_nothing(app, driver):
    driver.refused("invoke_menu", "Save Copy", **app.target, path=["File"])
    driver.refused("invoke_menu", "Nope", **app.target, path=["File", "Nope"])
    open_menus = [w for w in driver.ok("list_windows", pid=app.pid)["windows"] if w["layer"] >= 101 and w["is_on_screen"]]
    check(not open_menus, f"a menu was left open: {open_menus}")


@case("invoke_menu_extra", app="native")
def run_a_menu_bar_extra(app, driver):
    app.received(lambda: driver.ok("invoke_menu", **app.target, path=["File", "Toggle Extra"]), "^extra on$")
    try:
        app.received(lambda: driver.ok("invoke_menu_extra", pid=app.pid, path=["Extra Command"]), "^menu Extra Command$")
    finally:
        driver.ok("invoke_menu", **app.target, path=["File", "Toggle Extra"])


@case("act", app="native")
def answer_a_sheet(app, driver):
    app.received(lambda: driver.ok("act", **app.target, click="Show Alert"), "^hit Show Alert$")
    app.received(lambda: driver.ok("act", pid=app.pid, click="Back Out"), "^alert Back Out$")


@case("double_click", "act", app="native")
def open_a_file_in_an_open_panel(app, driver):
    driver.ok("act", **app.target, click="Open Panel")
    folder = until(lambda: panel_row(app, "sub"), 10, "the Open panel lists no folder")
    driver.ok("double_click", element_token=folder)
    file = until(lambda: panel_row(app, "inner.txt"), 10, "the folder did not open")
    app.received(lambda: driver.ok("double_click", element_token=file), "^panel ok inner.txt$")


@case("list_windows", "set_window_frame", "act", app="native")
def work_in_a_second_window(app, driver):
    app.received(lambda: driver.ok("act", **app.target, click="New Window"), "^hit New Window$")
    second = until(lambda: app.windows("Second"), 5, "the second window is not listed")[0]
    size = {key: second["bounds"][key] for key in ("width", "height")}
    move = {"pid": app.pid, "window_id": second["window_id"], "x": app.stage.origin[0] + 960, "y": app.stage.origin[1] + 60}
    driver.refused("set_window_frame", "fixed size", f"{size['width']:g}", **move, width=700, height=500)
    frame = driver.ok("set_window_frame", **move, **size)
    check(frame.get("effect") == "confirmed", f"the frame was not set: {frame['text'][:300]}")
    app.received(lambda: driver.ok("act", pid=app.pid, window_id=second["window_id"], click="Second Save"), "^hit Second Save")
    driver.ok("click", element_token=app.element("AXButton", window=second["window_id"], nth=1))
    until(lambda: not app.windows("Second"), 5, "the second window did not close")


# act

@case("act", app="native")
def act_clicks_what_it_was_told(app, driver):
    for words, want in (("Save", "hit Save"), ("the Delete invoice button", "hit Delete invoice"), ("Đồng ý", "hit Đồng ý"), ("Remember me", "hit Remember me")):
        reply = app.received(lambda: driver.ok("act", **app.target, click=words), f"^{want}")
        check(reply.get("clicked") is True, f"act clicked {words!r} but reported {reply['text'][:200]}")


@case("act", app="native")
def act_clicks_nothing_when_it_should_not(app, driver):
    for words, reasons in (("Print receipt", ["none"]), ("Edit", ["several"]), ("Locked", ["none", "unsure"])):
        reply = app.received(lambda: driver("act", **app.target, click=words), never=["^hit"])
        check(reply.get("clicked") is False and reply.get("reason") in reasons, f"act on {words!r} answered {reply['text'][:300]}")


@case("act", app="native")
def act_checks_what_it_was_asked_to_expect(app, driver):
    good = driver.ok("act", **app.target, click="Relabel", expect=[{"name": "Relabelled"}])
    check(good.get("clicked") is True, good["text"][:300])
    bad = driver("act", **app.target, click="Vanish", expect=[{"name": "Vanish", "timeout_ms": 500}])
    check(bad["failed"] and bad.get("clicked") is True, f"a failed check must still say it clicked: {bad['text'][:300]}")


@case("act")
def three_agents_act_at_once(driver, stage):
    app = stage.app("native")
    names = ["Save", "Delete invoice", "Đồng ý"]
    before, replies = len(app.lines()), {}
    threads = [threading.Thread(target=lambda name=name: replies.update({name: driver("act", **app.target, click=name)})) for name in names]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    hits = sorted(line.split(" state")[0] for line in app.lines()[before:] if line.startswith("hit"))
    check(hits == sorted(f"hit {name}" for name in names), f"three agents asked for {names}; the app received {hits}; {[r['text'][:150] for r in replies.values()]}")


# Batches, checks and pictures

@case("run_steps", app="native")
def run_steps_in_order_and_stop_at_a_miss(app, driver):
    app.received(lambda: driver.ok("run_steps", **app.target, steps=[
        {"click": {"name": "Save"}}, {"set_value": {"role": "textfield", "name": "Name", "value": "steps"}}]), "^hit Save", "^field steps$")
    app.received(lambda: driver.refused("run_steps", "No Such", **app.target, steps=[
        {"click": {"name": "Save"}}, {"click": {"name": "No Such"}, "timeout_ms": 300}, {"click": {"name": "Delete invoice"}}]),
        "^hit Save", never=["^hit Delete"])


@case("run_steps", app="native")
def gone_is_never_guessed(app, driver):
    gone = lambda name, wait: driver("run_steps", **app.target, steps=[{"expect": {"name": name, "gone": True, "timeout_ms": wait}}])
    check(not gone("No Such", 3000)["failed"], "a control that is not there was not reported gone")
    check(gone("Save", 300)["failed"], "a control on screen was reported gone")
    os.kill(app.pid, signal.SIGSTOP)
    try:
        frozen = gone("Save", 1000)
    finally:
        os.kill(app.pid, signal.SIGCONT)
    check(frozen["failed"] and "cannot tell" in frozen["text"], f"a frozen app made a control 'gone': {frozen['text'][:300]}")
    until(lambda: not driver("get_window_state", **app.target, include_screenshot=False).get("degraded"), 15, "the app did not recover")


@case("run_script", app="native")
def run_a_script(app, driver):
    script = "const a = await cua.getApp({pid: %d, windowId: %d}); await a.click({role: 'button', name: 'Save'}); return 6 * 7;" % (app.pid, app.window)
    reply = app.received(lambda: driver.ok("run_script", script=script), "^hit Save")
    check(reply.get("value") == 42, reply["text"][:300])
    driver.refused("run_script", "boom", script="throw new Error('boom')")


@case("verify_state", "zoom", app="native")
def verify_and_zoom(app, driver):
    seen = driver.ok("verify_state", **app.target, expect=[{"element": {"selector": {"role": "AXButton", "label_contains": "Delete"}, "exists": True}}])
    check(seen.get("status") == "satisfied", seen["text"][:300])
    app.look()
    driver.ok("zoom", **app.target, x1=0, y1=0, x2=300, y2=200)


@case("get_window_state", "get_desktop_state", "get_screen_size", app="native")
def take_pictures(app, driver):
    path = app.stage.folder / "window.png"
    app.look(screenshot_out_file=str(path))
    check(path.stat().st_size > 5000, "the screenshot is empty")
    driver.ok("get_desktop_state")
    driver.ok("get_screen_size")


@case("display_recording", app="native")
def record_the_agent_display(app, driver):
    path = app.stage.folder / "display.mp4"
    driver.ok("display_recording", action="start", display_id=app.stage.display, output_path=str(path))
    time.sleep(1.5)
    driver.ok("act", **app.target, click="Save")
    reply = driver.ok("display_recording", action="stop", display_id=app.stage.display)
    check(reply.get("finalized") is True and path.stat().st_size > 10000, reply["text"][:300])


@case("start_recording", "get_recording_state", "stop_recording", app="native")
def record_a_trajectory(app, driver):
    folder = app.stage.folder / "trajectory"
    driver.ok("start_recording", output_dir=str(folder))
    check("true" in driver.ok("get_recording_state")["text"].lower(), "recording is not reported")
    driver.ok("click", element_token=app.element("AXButton", "Save"))
    driver.ok("stop_recording")
    check(any(folder.rglob("*")), "the trajectory folder is empty")


# Refusals

@case("click", "scroll", "press_key", "drag", app="native")
def a_wrong_call_sends_nothing(app, driver):
    def wrong():
        driver.refused("scroll", "sideways", **app.target, x=100, y=300, direction="sideways")
        driver.refused("press_key", "nokey", **app.target, key="nokey")
        driver.refused("click", "at least 1", **app.target, x=100, y=100, count=0)
        driver.refused("click", "colour", **app.target, x=100, y=100, colour="red")
        driver.refused("click", element_token="s00000000:1")
        return {}
    app.received(wrong, never=["^raw", "^hit", "^pad"])


@case("act", app="native")
def every_tool_wants_an_intent(app, driver):
    for tool in tool_names(driver):
        reply = driver.raw(tool, {})
        check(reply["failed"] and "intent" in reply["text"], f"{tool} ran without an intent: {reply['text'][:200]}")


@case("act", app="native")
def act_rides_out_a_short_stall(app, driver):
    os.kill(app.pid, signal.SIGSTOP)
    threading.Timer(2, os.kill, (app.pid, signal.SIGCONT)).start()
    app.received(lambda: driver.ok("act", **app.target, click="Save"), "^hit Save")


@case("get_window_state", app="native")
def a_frozen_app_is_reported_frozen(app, driver):
    app.received(lambda: driver.ok("act", **app.target, click="Freeze"), "^hit Freeze$")
    time.sleep(0.5)
    state = driver("get_window_state", **app.target, include_screenshot=False)
    check("unresponsive" in state["text"], f"a frozen app was not called unresponsive: {state['text'][:300]}")
    until(lambda: "thawed" in app.lines(), 15, "the app did not thaw")


# Browser

@case("act", app="web")
def act_waits_for_a_page_just_opened(app, driver):
    deadline = time.time() + 120
    while True:
        reply = driver("act", **app.target, click="Save page")
        if reply.get("clicked"):
            break
        check(reply.get("reason") == "unread", f"a page still loading was called {reply.get('reason')!r}: {reply['text'][:300]}")
        check(time.time() < deadline, "the page never became readable")
        time.sleep(3)
    until(lambda: any(line.startswith("click save") for line in app.lines()), 5, f"the page was not clicked: {app.lines()}")


@case("click", "double_click", "right_click", app="web")
def pixel_clicks_reach_a_page_once(app, driver):
    before = len(app.lines())
    for tool, event in (("click", "click"), ("double_click", "dblclick"), ("right_click", "contextmenu")):
        at = app.spot("play")
        app.received(lambda: driver.ok(tool, **app.target, **at), f"^{event} play .*trusted=true")
    clicks = [line for line in app.lines()[before:] if line.startswith("click play")]
    check(len(clicks) == 3 and "active=true" in clicks[0], f"one click and one double click arrived as {clicks}")
    driver("press_key", **app.target, key="escape")


@case("type_text", "set_value", app="web")
def type_in_a_page(app, driver):
    app.received(lambda: driver.ok("type_text", element_token=app.element("AXTextField", "Name"), text="xin chào"), "^field xin chào$")


# Java

@case("act", app="java")
def java_click_a_button(app, driver):
    app.received(lambda: driver.ok("act", **app.target, click="Press Me"), "^hit Press Me$")
    at = app.spot("Press Me")
    app.received(lambda: driver.ok("click", **app.target, **at), "^hit Press Me$")


@case("act", app="java")
def java_click_into_a_text_field(app, driver):
    app.received(lambda: driver.ok("act", **app.target, click="Name"), "^raw press in frame JTextField", never=["^hit", "^menu"])


@case("type_text", "press_key", app="java")
def java_typing_is_refused_not_lost(app, driver):
    driver.refused("type_text", "Java", "foreground", **app.target, text="abc")
    driver.refused("press_key", "Java", "foreground", **app.target, key="a")


@case("act", app="java")
def java_run_menu_commands_once(app, driver):
    for path in (["Data", "Import One"], ["Help", "About"], ["Data", "More", "Deep"]):
        def walk():
            for name in path:
                reply = driver.ok("act", pid=app.pid, click=name)
                check(reply.get("clicked") is True, f"act did not click {name!r}: {reply['text'][:400]}")
            return reply
        app.received(walk, f"^menu {path[-1]}$")
        # A menu left open would run its command again on the next click.
        app.received(lambda: driver.ok("click", **app.target, **app.spot("Press Me")), "^hit Press Me$", never=["^menu"])


@case("click", app="java")
def java_click_a_title_again_runs_nothing(app, driver):
    title = app.spot("Data")
    driver.ok("click", **app.target, **title)
    # Java may show the menu again instead of closing it: it takes the real pointer's
    # place, not the click's, to tell its title bar from its content.
    app.received(lambda: driver.ok("click", **app.target, **title), never=["^menu"])
    app.received(lambda: driver.ok("click", **app.target, **app.spot("Name")), never=["^menu"])
    app.received(lambda: driver.ok("click", **app.target, **app.spot("Press Me")), "^hit Press Me$", never=["^menu"])


@case("click", app="java")
def java_an_item_of_a_closed_menu_is_not_clicked(app, driver):
    driver.ok("click", **app.target, **app.spot("Data"))
    item = app.element("AXMenuItem", "Import One")
    driver.ok("click", **app.target, **app.spot("Name"))
    # Its place on screen is now the button below, which must not get the click.
    app.received(lambda: driver("click", element_token=item), never=["^menu", "^hit", "^raw press in"])


@case("act", app="java")
def java_answer_a_dialog_from_a_menu(app, driver):
    driver.ok("act", **app.target, click="Data")
    app.received(lambda: driver.ok("act", pid=app.pid, click="Ask"), "^menu Ask$")
    app.received(lambda: driver.ok("act", pid=app.pid, click="No"), "^dialog 1$")


# Sessions, housekeeping and transports

@case("start_session", "get_session", "list_sessions", "end_session")
def sessions_start_and_end(driver, stage):
    name = driver.session + "-side"
    driver.ok("start_session", session=name)
    check(name in driver.ok("list_sessions")["text"], "the session is not listed")
    driver.ok("get_session", session=name)
    driver.ok("end_session", session=name)
    check(name not in driver.ok("list_sessions")["text"], "the session is still listed")


@case("get_agent_cursor_state", "set_agent_cursor_badge", "set_agent_cursor_enabled", "set_agent_cursor_motion", "set_agent_cursor_theme")
def the_agent_cursor_can_be_set(driver, stage):
    driver.ok("get_agent_cursor_state")
    driver.ok("set_agent_cursor_badge", show_session_label=True)
    driver.ok("set_agent_cursor_motion", style="classic")
    driver.refused("set_agent_cursor_theme", theme_id="no-such-theme")
    driver.ok("set_agent_cursor_enabled", enabled=False)
    driver.ok("set_agent_cursor_enabled", enabled=True)


@case("health_report", "check_permissions", "get_config", "get_guide", "list_apps", "page")
def the_driver_describes_itself(driver, stage):
    for tool in ("health_report", "check_permissions", "get_config", "get_guide", "list_apps"):
        driver.ok(tool)
    app = stage.app("native")
    check("Delete invoice" in driver.ok("page", **app.target, action="get_text")["text"], "page did not read the window")


@case("act")
def agents_connect_over_mcp(driver, stage):
    app = stage.app("native")
    client = Mcp(driver.binary, "--legacy-mcp")
    tools = client.ask("tools/list", {})["result"]["tools"]
    check(all("intent" in tool["inputSchema"].get("required", []) for tool in tools), "a tool does not ask for an intent")
    call = lambda **arguments: client.ask("tools/call", {"name": "act", "arguments": arguments})
    check("intent" in json.dumps(call(**app.target, click="Save")), "a call without an intent was not refused")
    app.received(lambda: call(**app.target, click="Save", intent="live check over MCP", session=driver.session + "-mcp"), "^hit Save")
    check(client.close() == 0, "the MCP server did not exit cleanly")


@case("list_apps", restart=True)
def the_driver_comes_back_after_it_stops(driver, stage):
    client = Mcp(driver.binary, "--legacy-mcp")
    listing = {"name": "list_apps", "arguments": {"intent": "live check of a restart"}}
    check(not client.ask("tools/call", listing)["result"].get("isError"), "MCP did not work before the stop")
    for over_mcp in (False, True):
        old = driver.daemon()
        os.kill(old, signal.SIGKILL)
        until(lambda: not running(old), 5, "the driver did not stop")
        if over_mcp:
            until(lambda: not client.ask("tools/call", listing).get("result", {"isError": True}).get("isError"), 20, "an open MCP connection never got the driver back")
        else:
            driver.ok("list_apps")
        check(driver.daemon() not in (None, old), "no new driver is running")
    client.close()


@case("launch_app", "quit_app", "kill_app")
def quit_and_kill_an_app(driver, stage):
    for tool in ("quit_app", "kill_app"):
        app = stage.open_native()
        driver.ok(tool, pid=app.pid)
        until(lambda: not running(app.pid), 5, f"{tool} left the app running")
        check(("quit" in app.lines()) == (tool == "quit_app"), f"{tool} did not end the app its own way: {app.lines()[-2:]}")
    driver.refused("launch_app", "APP_NOT_INSTALLED", name="No Such App Zz")


@case("act")
def the_model_unloads_when_idle_and_comes_back(driver, stage):
    app = stage.app("native")
    driver.ok("act", **app.target, click="Save")
    until(lambda: not model_running(), 80, "the model still holds memory after a minute without work")
    app.received(lambda: driver.ok("act", **app.target, click="Save"), "^hit Save", timeout=1)


def tool_names(driver):
    import subprocess
    listed = subprocess.run([driver.binary, "list-tools"], capture_output=True, text=True, check=True).stdout
    return [line.split(":")[0] for line in listed.splitlines() if re.match(r"[a-z_]+:", line)]


def panel_row(app, name):
    for window in app.windows():
        state = app.driver("get_window_state", pid=app.pid, window_id=window["window_id"], include_screenshot=False, tree_format="both", full_output=True)
        for element in state.get("elements", []):
            if element.get("value") == name and "AXOpen" in " ".join(element.get("actions", [])):
                return element["element_token"]


def running(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


def model_running():
    import subprocess
    return subprocess.run(["pgrep", "-x", "cua-chooser"], capture_output=True).returncode == 0


def user_is_moving():
    import ctypes
    quartz = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
    quartz.CGEventSourceSecondsSinceLastEventType.restype = ctypes.c_double
    quartz.CGEventSourceSecondsSinceLastEventType.argtypes = [ctypes.c_int, ctypes.c_uint32]
    return quartz.CGEventSourceSecondsSinceLastEventType(1, 5) < 5
