import AppKit
import SwiftUI
import UniformTypeIdentifiers

enum PluginSetupMode: String, Identifiable {
    case add, importManifest, manage
    var id: Self { self }
    var title: String {
        switch self {
        case .add: return "Add Command"
        case .importManifest: return "Import Manifest"
        case .manage: return "Manage Plugins"
        }
    }
}

extension Workshop {
    var pluginSetupCommands: [KajoCommand] {
        [PluginSetupMode.add, .importManifest, .manage].map { mode in
            KajoCommand(title: mode.title + "…", detail: "Plugin setup") { self.pluginSetup = mode }
        }
    }
}

private final class PluginSetupDraft: ObservableObject {
    @Published var name = ""
    @Published var executable = ""
    @Published var arguments = ""
    @Published var id = ""
    @Published var context = PluginCommand.Context.none
    @Published var confirmation = false
    @Published var preview: PluginImport?
    /// The manifest file previewed: registering reads it again, by its stamp.
    @Published var previewPath: String?
    @Published var error: String?
    @Published var busy = false
    @Published var removeTarget: PluginManifest?
    @Published var showRemoval = false
}

struct PluginSetupView: View {
    @ObservedObject var model: Workshop
    let mode: PluginSetupMode
    @StateObject private var draft = PluginSetupDraft()
    @FocusState private var nameFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(mode.title).font(.title2.bold())
            switch mode {
            case .add:
                Form {
                    TextField("Command name", text: $draft.name).focused($nameFocused)
                    HStack {
                        TextField("Executable path", text: $draft.executable)
                        Button("Browse…") { chooseFile { draft.executable = $0 } }
                    }
                    LabeledContent("Arguments") {
                        TextEditor(text: $draft.arguments).font(.body.monospaced()).frame(height: 64)
                            .accessibilityLabel("Arguments, one per line")
                    }
                    Text("One argument per line. Kajo passes each literally, without a shell.")
                        .font(.caption).foregroundStyle(.secondary)
                    Picker("Give this command", selection: $draft.context) {
                        ForEach(PluginCommand.Context.allCases, id: \.self) { Text($0.title).tag($0) }
                    }
                    Toggle("Ask before running", isOn: $draft.confirmation)
                    DisclosureGroup("Advanced") {
                        TextField("Plugin ID (optional)", text: $draft.id)
                    }
                }.formStyle(.grouped).frame(minHeight: 355)
                Text("Adding never runs the command. When run, it has your user permissions.")
                    .font(.caption).foregroundStyle(.secondary)
            case .importManifest:
                Text("Choose a local JSON manifest. Review what it runs and what input it receives before adding it.")
                Button(draft.preview == nil ? "Choose Manifest…" : "Choose Another…") {
                    chooseFile(jsonOnly: true) { path in
                        draft.preview = nil
                        draft.previewPath = path
                        perform({ try Plugins.preview(path) }) { draft.preview = $0 }
                    }
                }.disabled(draft.busy)
                if let preview = draft.preview {
                    ScrollView {
                        Text(preview.summary).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }.frame(maxHeight: 230)
                }
            case .manage:
                Text("Removing a registration leaves the executable and its saved shortcuts on disk.")
                let users = model.pluginManifests.filter { !$0.bundled }
                if users.isEmpty {
                    Text("No user plugins registered. Kajo manages its bundled Git and Workflow plugins.")
                        .foregroundStyle(.secondary)
                } else {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 10) {
                            ForEach(users, id: \.id) { plugin in
                                HStack {
                                    VStack(alignment: .leading) {
                                        Text(plugin.label)
                                        Text(plugin.executable).font(.caption).foregroundStyle(.secondary)
                                            .lineLimit(1).truncationMode(.middle).help(plugin.executable)
                                    }
                                    Spacer()
                                    Button("Remove…") { draft.removeTarget = plugin; draft.showRemoval = true }
                                        .accessibilityLabel("Remove \(plugin.label)")
                                }
                            }
                        }
                    }.frame(maxHeight: 250)
                }
            }
            if let error = draft.error { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            HStack {
                if draft.busy { ProgressView().controlSize(.small) }
                Spacer()
                Button(mode == .manage ? "Done" : "Cancel") { model.pluginSetup = nil }
                    .keyboardShortcut(.cancelAction).disabled(draft.busy)
                if mode != .manage {
                    Button(mode == .add ? "Add Command" : "Register Plugin", action: save)
                        .keyboardShortcut(.defaultAction)
                        .disabled(draft.busy || (mode == .add ? draft.name.isEmpty || draft.executable.isEmpty : draft.preview == nil))
                }
            }
        }.padding(18).frame(width: 550)
            .onAppear { if mode == .add { nameFocused = true } }
            .interactiveDismissDisabled(draft.busy)
            .confirmationDialog("Remove plugin registration?", isPresented: $draft.showRemoval, presenting: draft.removeTarget) { plugin in
                Button("Remove \(plugin.label)", role: .destructive) {
                    perform({ try Plugins.remove(plugin.id) }) {
                        model.status = "Removed \(plugin.label)."
                        model.loadPlugins()
                        model.pluginSetupChanged = true
                    }
                }
            }
    }

    private func save() {
        if mode == .add {
            let name = draft.name.trimmingCharacters(in: .whitespacesAndNewlines)
            let (id, executable, arguments, context, confirmation) = (draft.id, draft.executable,
                draft.arguments.isEmpty ? [] : draft.arguments.components(separatedBy: "\n"), draft.context, draft.confirmation)
            perform({
                try Plugins.add(id: id, name: name, executable: executable, arguments: arguments,
                                context: context, confirm: confirmation)
            }) { didRegister(name) }
        } else if let preview = draft.preview, let path = draft.previewPath {
            perform({ try Plugins.register(path: path, revision: preview.revision) }) {
                didRegister(preview.manifest.label)
            }
        }
    }

    private func didRegister(_ label: String) {
        model.status = "Added \(label)."
        model.pluginSetupChanged = true
        model.pluginSetup = nil
    }

    private func chooseFile(jsonOnly: Bool = false, use: @escaping (String) -> Void) {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = false
        if jsonOnly { panel.allowedContentTypes = [.json] }
        panel.begin { response in
            if response == .OK, let path = panel.url?.path { use(path) }
        }
    }

    private func perform<T>(_ work: @escaping () throws -> T, then: @escaping (T) -> Void) {
        guard !draft.busy else { return }
        draft.busy = true
        draft.error = nil
        model.pluginLoadQueue.async {
            let result = Result(catching: work)
            DispatchQueue.main.async {
                draft.busy = false
                switch result {
                case let .success(value): then(value)
                case let .failure(problem): draft.error = problem.localizedDescription
                }
            }
        }
    }
}
