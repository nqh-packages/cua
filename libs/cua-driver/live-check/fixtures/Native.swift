// SPDX-License-Identifier: MIT
import AppKit

let logPath = ProcessInfo.processInfo.environment["LIVE_CHECK_LOG"] ?? "/dev/null"
let logFile: FileHandle? = {
    if !FileManager.default.fileExists(atPath: logPath) {
        FileManager.default.createFile(atPath: logPath, contents: nil)
    }
    let file = FileHandle(forWritingAtPath: logPath)
    file?.seekToEndOfFile()
    return file
}()
func log(_ text: String) { logFile?.write((text + "\n").data(using: .utf8)!) }

final class Flipped: NSView { override var isFlipped: Bool { true } }

final class Pad: NSView {
    override var isFlipped: Bool { true }
    override func draw(_ dirty: NSRect) { NSColor.systemTeal.setFill(); dirty.fill() }
    func note(_ kind: String, _ event: NSEvent) {
        let p = convert(event.locationInWindow, from: nil)
        log("pad \(kind) n=\(event.type == .scrollWheel ? 0 : event.clickCount) at \(Int(p.x)),\(Int(p.y))")
    }
    override func mouseDown(with event: NSEvent) { note("down", event) }
    override func mouseUp(with event: NSEvent) { note("up", event) }
    override func mouseDragged(with event: NSEvent) { note("drag", event) }
    override func rightMouseDown(with event: NSEvent) { note("right", event) }
    override func otherMouseDown(with event: NSEvent) { note("middle", event) }
    override func scrollWheel(with event: NSEvent) { note("scroll \(event.scrollingDeltaY < 0 ? "down" : "up")", event) }
}

final class App: NSObject, NSApplicationDelegate, NSTableViewDataSource, NSTableViewDelegate, NSTextFieldDelegate, NSTextViewDelegate {
    var window: NSWindow!
    var extras: [NSWindow] = []
    var status: NSStatusItem?
    let table = NSTableView()

    func button(_ title: String, _ frame: NSRect, in view: NSView, _ action: Selector = #selector(hit)) -> NSButton {
        let button = NSButton(title: title, target: self, action: action)
        button.frame = frame
        view.addSubview(button)
        return button
    }

    @objc func hit(_ sender: NSButton) { log("hit \(sender.title) state=\(sender.state.rawValue)") }
    @objc func menuHit(_ sender: NSMenuItem) { log("menu \(sender.title)") }
    @objc func vanish(_ sender: NSButton) { log("hit Vanish"); sender.removeFromSuperview() }
    @objc func relabel(_ sender: NSButton) { log("hit \(sender.title)"); sender.title = "Relabelled" }
    @objc func popped(_ sender: NSPopUpButton) { log("popup \(sender.titleOfSelectedItem ?? "")") }
    @objc func slid(_ sender: NSSlider) { log("slider \(Int(sender.doubleValue))") }
    @objc func rowDouble() { log("table double \(table.clickedRow)") }
    @objc func freeze(_ sender: NSButton) {
        log("hit Freeze")
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { Thread.sleep(forTimeInterval: 8); log("thawed") }
    }
    @objc func alert(_ sender: NSButton) {
        log("hit Show Alert")
        let alert = NSAlert()
        alert.messageText = "Really?"
        alert.addButton(withTitle: "Proceed")
        alert.addButton(withTitle: "Back Out")
        alert.beginSheetModal(for: window) { log("alert \($0 == .alertFirstButtonReturn ? "Proceed" : "Back Out")") }
    }
    @objc func panel(_ sender: NSButton) {
        log("hit Open Panel")
        let panel = NSOpenPanel()
        panel.directoryURL = URL(fileURLWithPath: ProcessInfo.processInfo.environment["LIVE_CHECK_FOLDER"] ?? "/")
        panel.beginSheetModal(for: window) { log("panel \($0 == .OK ? "ok" : "cancel") \(panel.url?.lastPathComponent ?? "")") }
    }
    @objc func second(_ sender: NSButton) {
        log("hit New Window")
        let extra = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 320, height: 160), styleMask: [.titled, .closable], backing: .buffered, defer: false)
        extra.title = "Second"
        extra.isReleasedWhenClosed = false
        extra.setFrameTopLeftPoint(NSPoint(x: window.frame.minX + 60, y: window.frame.maxY - 60))
        _ = button("Second Save", NSRect(x: 20, y: 60, width: 140, height: 30), in: extra.contentView!)
        extra.orderFront(nil)
        extras.append(extra)
    }
    @objc func toggleExtra(_ sender: NSMenuItem) {
        if let item = status { NSStatusBar.system.removeStatusItem(item); status = nil; log("extra off"); return }
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.button?.title = "LC"
        item.menu = NSMenu()
        item.menu!.addItem(withTitle: "Extra Command", action: #selector(menuHit), keyEquivalent: "").target = self
        status = item
        log("extra on")
    }

    func numberOfRows(in tableView: NSTableView) -> Int { 60 }
    func tableView(_ tableView: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
        let cell = NSTextField(labelWithString: "Row \(row)")
        return cell
    }
    func tableViewSelectionDidChange(_ notification: Notification) { log("table select \(table.selectedRow)") }
    func controlTextDidChange(_ note: Notification) { log("field \((note.object as! NSTextField).stringValue)") }
    func textDidChange(_ note: Notification) { log("notes \((note.object as! NSTextView).string.replacingOccurrences(of: "\n", with: "\\n"))") }

    func menus() {
        let bar = NSMenu()
        func add(_ title: String) -> NSMenu {
            let item = NSMenuItem(); bar.addItem(item)
            let menu = NSMenu(title: title); item.submenu = menu
            return menu
        }
        add("App").addItem(withTitle: "Quit", action: #selector(NSApplication.terminate), keyEquivalent: "q")
        let file = add("File")
        let copy = file.addItem(withTitle: "Save Copy", action: #selector(menuHit), keyEquivalent: "s")
        copy.keyEquivalentModifierMask = [.command, .shift]
        copy.target = self
        let recent = file.addItem(withTitle: "Recent", action: nil, keyEquivalent: "")
        recent.submenu = NSMenu(title: "Recent")
        recent.submenu!.addItem(withTitle: "a.txt", action: #selector(menuHit), keyEquivalent: "").target = self
        file.addItem(withTitle: "Toggle Extra", action: #selector(toggleExtra), keyEquivalent: "").target = self
        let edit = add("Edit")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll), keyEquivalent: "a")
        NSApp.mainMenu = bar
    }

    func applicationDidFinishLaunching(_ note: Notification) {
        menus()
        window = NSWindow(contentRect: NSRect(x: 100, y: 100, width: 860, height: 620), styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.title = "Live check"
        let root = Flipped(frame: NSRect(x: 0, y: 0, width: 860, height: 620))
        window.contentView = root
        var spots: [(String, NSView)] = []
        func at(_ column: Int, _ row: Int, _ width: Int = 130) -> NSRect { NSRect(x: 20 + column * 140, y: 20 + row * 40, width: width, height: 30) }
        spots.append(("Save", button("Save", at(0, 0), in: root)))
        _ = button("Delete invoice", at(1, 0), in: root)
        _ = button("Đồng ý", at(2, 0), in: root)
        let locked = button("Locked", at(3, 0), in: root); locked.isEnabled = false
        _ = button("Edit", at(4, 0, 60), in: root)
        _ = button("Edit", NSRect(x: 650, y: 20, width: 60, height: 30), in: root)
        _ = button("Relabel", at(0, 1), in: root, #selector(relabel))
        _ = button("Vanish", at(1, 1), in: root, #selector(vanish))
        _ = button("Show Alert", at(2, 1), in: root, #selector(alert))
        _ = button("Open Panel", at(3, 1), in: root, #selector(panel))
        _ = button("New Window", at(4, 1), in: root, #selector(second))
        _ = button("Freeze", NSRect(x: 730, y: 60, width: 110, height: 30), in: root, #selector(freeze))
        let remember = button("Remember me", at(0, 2), in: root); remember.setButtonType(.switch)
        let popup = NSPopUpButton(frame: at(1, 2)); popup.addItems(withTitles: ["Small", "Medium", "Large"])
        popup.target = self; popup.action = #selector(popped); popup.setAccessibilityLabel("Size"); root.addSubview(popup)
        let slider = NSSlider(value: 20, minValue: 0, maxValue: 100, target: self, action: #selector(slid))
        slider.frame = at(2, 2); slider.setAccessibilityLabel("Volume"); root.addSubview(slider); spots.append(("Volume", slider))
        let name = NSTextField(frame: NSRect(x: 440, y: 104, width: 180, height: 24))
        name.setAccessibilityLabel("Name"); name.delegate = self; root.addSubview(name); spots.append(("Name", name))
        let notes = NSTextView(frame: NSRect(x: 640, y: 100, width: 200, height: 60))
        notes.setAccessibilityLabel("Notes"); notes.delegate = self; root.addSubview(notes); spots.append(("Notes", notes))

        let list = NSScrollView(frame: NSRect(x: 20, y: 180, width: 260, height: 420))
        list.hasVerticalScroller = true
        table.addTableColumn(NSTableColumn(identifier: .init("name"))); table.headerView = nil
        table.dataSource = self; table.delegate = self; table.target = self; table.doubleAction = #selector(rowDouble)
        table.menu = NSMenu(); table.menu!.addItem(withTitle: "Row Command", action: #selector(menuHit), keyEquivalent: "").target = self
        list.documentView = table; root.addSubview(list); spots.append(("list", list))

        let area = NSScrollView(frame: NSRect(x: 300, y: 180, width: 220, height: 200))
        area.hasVerticalScroller = true
        let tall = Flipped(frame: NSRect(x: 0, y: 0, width: 200, height: 1200)); area.documentView = tall
        _ = button("Shown Top", NSRect(x: 10, y: 10, width: 160, height: 30), in: tall)
        _ = button("Hidden Deep", NSRect(x: 10, y: 1140, width: 160, height: 30), in: tall)
        root.addSubview(area); spots.append(("area", area))
        area.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(forName: NSView.boundsDidChangeNotification, object: area.contentView, queue: nil) { _ in log("area at \(Int(area.contentView.bounds.minY))") }

        let pad = Pad(frame: NSRect(x: 540, y: 180, width: 300, height: 200)); pad.setAccessibilityElement(true)
        pad.setAccessibilityRole(.image); pad.setAccessibilityLabel("Pad"); root.addSubview(pad); spots.append(("Pad", pad))

        NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown, .keyDown]) { event in
            let p = event.locationInWindow
            if event.type == .keyDown { log("raw key \(event.keyCode) \(event.charactersIgnoringModifiers ?? "") mods=\(event.modifierFlags.intersection([.command, .shift, .option, .control]).rawValue)") }
            else { log("raw press n=\(event.clickCount) at \(Int(p.x)),\(Int(p.y))") }
            return event
        }
        for (name, seen) in [("app active", NSApplication.didBecomeActiveNotification), ("app inactive", NSApplication.didResignActiveNotification), ("window key", NSWindow.didBecomeKeyNotification), ("window not key", NSWindow.didResignKeyNotification)] {
            NotificationCenter.default.addObserver(forName: seen, object: nil, queue: nil) { _ in log("state \(name)") }
        }
        window.orderFront(nil)
        for (name, view) in spots {
            let box = view.convert(view.bounds, to: nil)
            log("spot \(name) \(Int(box.midX)) \(Int(window.frame.height - box.midY)) \(Int(box.width)) \(Int(box.height))")
        }
        log("ready")
    }
    func applicationWillTerminate(_ note: Notification) { log("quit") }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = App()
app.delegate = delegate
app.run()
