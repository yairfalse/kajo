import AppKit
import SwiftUI

final class Workshop: ObservableObject {
    @Published var newProjectName = ""
    @Published var workspace = Workspace()
    @Published var project: UUID?
    @Published var repository: String?
    @Published var selection = ""
    @Published var kind = Selection.commit
    @Published var inspector: ViewData?
    @Published var status = ""
    @Published var busy = false
    private var directory: URL?
    private var server: LocalServer?

    func start() {
        do {
            let directory = try LocalTransport.directory()
            let server = try LocalServer(directory: directory)
            workspace = try Workspace.load(from: directory.appendingPathComponent("workspace.json"))
            self.directory = directory
            self.server = server
            project = workspace.projects.first?.id
            repository = repositories.first
            server.serve { [weak self] request in
                let view = try Inspector.inspect(request)
                DispatchQueue.main.sync { self?.show(view) }
            }
        } catch { status = error.localizedDescription }
    }

    var repositories: [String] { workspace.projects.first { $0.id == project }?.repositories ?? [] }

    func addProject(_ name: String) {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        var next = workspace
        let new = Project(name: name)
        next.projects.append(new)
        if save(next) { project = new.id; repository = nil }
    }

    func addRepository() {
        guard let project else { status = "Create a project first."; return }
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.prompt = "Register"
        panel.begin { [weak self] result in
            guard result == .OK, let url = panel.url, let self else { return }
            DispatchQueue.global(qos: .userInitiated).async {
                let result = Result {
                    let git = try Git.read(in: url.path, ["rev-parse", "--show-toplevel"])
                    let path = String(git.text.dropLast()) // rev-parse appends exactly one newline.
                    guard !git.truncated, path.hasPrefix("/") else { throw KajoError("Git did not identify a worktree.") }
                    return path
                }
                DispatchQueue.main.async { self.register(result, in: project) }
            }
        }
    }

    private func register(_ result: Result<String, Error>, in project: UUID) {
        do {
            let path = try result.get()
            var next = workspace
            guard let index = next.projects.firstIndex(where: { $0.id == project }) else { return }
            if !next.projects[index].repositories.contains(path) { next.projects[index].repositories.append(path) }
            if save(next) { self.project = project; repository = path }
        } catch { status = error.localizedDescription }
    }

    private func save(_ next: Workspace) -> Bool {
        do {
            guard let directory else { throw KajoError("Workspace is unavailable. Fix the startup error and reopen Kajo.") }
            try next.save(to: directory.appendingPathComponent("workspace.json"))
            workspace = next
            status = "Workspace saved."
            return true
        } catch { status = error.localizedDescription; return false }
    }

    func terminal() {
        guard let repository else { status = "Select a repository first."; return }
        guard FileManager.default.fileExists(atPath: repository) else { status = "Repository directory is unavailable."; return }
        guard let ghostty = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.mitchellh.ghostty") else {
            status = "Install Ghostty to open a terminal from Kajo."
            return
        }
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.createsNewApplicationInstance = true
        configuration.arguments = ["--working-directory=\(repository)", "--initial-window=true",
                                   "--quit-after-last-window-closed=true"]
        NSWorkspace.shared.openApplication(at: ghostty, configuration: configuration) { [weak self] _, error in
            DispatchQueue.main.async { self?.status = error?.localizedDescription ?? "Opened Ghostty for \(repository)." }
        }
    }

    func inspect() {
        guard !busy else { return }
        busy = true
        let request = Request(kind: kind, value: selection, directory: repository)
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try Inspector.inspect(request) }
            DispatchQueue.main.async {
                guard let self else { return }
                self.busy = false
                switch result {
                case let .success(view): self.show(view)
                case let .failure(error): self.status = error.localizedDescription
                }
            }
        }
    }

    private func show(_ view: ViewData) {
        inspector = view
        status = "Inspecting \(view.title)."
    }
}

struct WorkshopView: View {
    @ObservedObject var model: Workshop

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                TextField("New project name", text: $model.newProjectName).onSubmit(addProject)
                Button("Add Project", action: addProject)
                Spacer()
                Button("Open in Ghostty", action: model.terminal)
                    .keyboardShortcut("t", modifiers: [.command, .shift]).disabled(model.repository == nil)
            }
            HStack {
                Picker("Project", selection: $model.project) {
                    Text("Choose a project").tag(UUID?.none)
                    ForEach(model.workspace.projects) { Text($0.name).tag(Optional($0.id)) }
                }.onChange(of: model.project) { _, _ in
                    if !model.repositories.contains(model.repository ?? "") { model.repository = model.repositories.first }
                }
                Picker("Repository", selection: $model.repository) {
                    Text("Choose a repository").tag(String?.none)
                    ForEach(model.repositories, id: \.self) { Text($0).tag(Optional($0)) }
                }
                Button("Register…", action: model.addRepository).disabled(model.project == nil)
            }
            Divider()
            HStack {
                Picker("Inspect", selection: $model.kind) {
                    Text("Git commit").tag(Selection.commit)
                    Text("Local path").tag(Selection.path)
                    Text("JSON").tag(Selection.json)
                }.fixedSize()
                TextField("Selection", text: $model.selection).onSubmit(model.inspect)
                Button("Paste & Inspect") {
                    guard let text = NSPasteboard.general.string(forType: .string) else { return }
                    model.selection = text
                    model.inspect()
                }.keyboardShortcut("i", modifiers: [.command, .shift]).disabled(model.busy)
                Button("Inspect", action: model.inspect).disabled(model.busy)
            }
            if let inspector = model.inspector {
                Text(inspector.title).font(.headline).textSelection(.enabled)
                if let tree = inspector.tree {
                    ScrollView { OutlineGroup([tree], id: \.id, children: \.branches) { node in
                        HStack(alignment: .top) {
                            Text(node.key).fontWeight(.semibold)
                            Text(node.value).foregroundStyle(.secondary)
                        }.font(.system(.body, design: .monospaced)).textSelection(.enabled)
                    }.padding(8) }
                } else {
                    ScrollView([.vertical, .horizontal]) {
                        Text(inspector.text).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading).padding(8)
                    }
                }
            } else {
                Spacer()
                Text("Register a Git worktree, open its terminal, then inspect a selected commit or pipe in JSON.")
                    .foregroundStyle(.secondary)
                Spacer()
            }
            Divider()
            Text(model.status.isEmpty ? "⌘⇧T  Ghostty    ⌘⇧I  Paste & Inspect" : model.status)
                .font(.callout).foregroundStyle(.secondary).textSelection(.enabled)
        }.padding(12).frame(minWidth: 660, minHeight: 350)
    }

    private func addProject() { model.addProject(model.newProjectName); model.newProjectName = "" }
}

extension JSONNode {
    var branches: [JSONNode]? { children.isEmpty ? nil : children }
}

final class KajoApp: NSObject, NSApplicationDelegate {
    private var window: NSWindow?
    private let model = Workshop()

    func applicationDidFinishLaunching(_ notification: Notification) {
        model.start()
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 580),
                              styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
        window.title = "Kajo — Workshop"
        window.contentView = NSHostingView(rootView: WorkshopView(model: model))
        window.center()
        window.makeKeyAndOrderFront(nil)
        self.window = window
        NSApplication.shared.activate(ignoringOtherApps: true)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

func cli(_ args: [String]) throws {
    let usage = """
    Usage: kajo view json < file.json
           kajo inspect commit HEX [DIRECTORY]
           kajo inspect path PATH [DIRECTORY]
    Run Kajo.app before publishing. Inspection is local and read-only.
    """
    if args == ["--help"] || args == ["help"] { print(usage); return }
    let request: Request
    switch args.first {
    case "view" where args == ["view", "json"]:
        let data = try readBounded(.standardInput, limit: Inspector.outputLimit)
        guard data.count <= Inspector.outputLimit, let text = String(data: data, encoding: .utf8) else {
            throw KajoError("Expected at most 512 KiB of UTF-8 JSON.")
        }
        request = Request(kind: .json, value: text)
    case "inspect" where (3...4).contains(args.count):
        guard let kind = Selection(rawValue: args[1]), kind != .json else { throw KajoError(usage) }
        let directory = URL(fileURLWithPath: args.count == 4 ? args[3] : FileManager.default.currentDirectoryPath).path
        request = Request(kind: kind, value: args[2], directory: directory)
    default: throw KajoError(usage)
    }
    let reply = try LocalTransport.call(request, directory: LocalTransport.directory())
    guard reply.version == 1 else { throw KajoError("Unsupported reply version.") }
    if let error = reply.error { throw KajoError(error) }
    print("Opened \(request.kind.rawValue) in Kajo.")
}

if CommandLine.arguments.count > 1 {
    do { try cli(Array(CommandLine.arguments.dropFirst())) }
    catch {
        // Error text can contain untrusted Git output; don't re-emit terminal control characters.
        let message = error.localizedDescription.unicodeScalars.map {
            CharacterSet.controlCharacters.contains($0) && $0 != "\n" && $0 != "\t" ? "�" : String($0)
        }.joined()
        FileHandle.standardError.write(Data("kajo: \(message)\n".utf8))
        exit(1)
    }
} else {
    let app = NSApplication.shared
    _ = app.setActivationPolicy(.regular)
    let menu = NSMenu()
    let application = NSMenuItem()
    application.submenu = NSMenu()
    application.submenu?.addItem(withTitle: "Quit Kajo", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
    menu.addItem(application)
    let edit = NSMenuItem()
    edit.submenu = NSMenu(title: "Edit")
    edit.submenu?.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
    edit.submenu?.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
    edit.submenu?.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
    menu.addItem(edit)
    app.mainMenu = menu
    let delegate = KajoApp()
    app.delegate = delegate
    app.run()
}
