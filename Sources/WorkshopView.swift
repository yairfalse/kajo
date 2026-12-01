import AppKit
import SwiftUI

struct WorkshopView: View {
    @ObservedObject var model: Workshop

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                TextField("New project name", text: $model.newProjectName).onSubmit(addProject)
                Button("Add Project", action: addProject)
                Spacer()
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
                }.disabled(model.busy)
                Button("Inspect", action: model.inspect).disabled(model.busy)
            }
            Divider()
            Text(model.status.isEmpty ? workshopHint : model.status)
                .font(.callout).foregroundStyle(.secondary).textSelection(.enabled)
        }.padding(12).frame(minWidth: 380, minHeight: 350)
    }

    private func addProject() { model.addProject(model.newProjectName); model.newProjectName = "" }

    private var workshopHint: String {
        [("new-shell", "New Shell"), ("inspect-commit", "Inspect Commit")]
            .compactMap { id, title in model.shortcutLabel("builtin." + id).map { "\($0)  \(title)" } }
            .joined(separator: "    ")
    }
}
