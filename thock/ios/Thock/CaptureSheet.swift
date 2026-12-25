import SwiftUI
import ThockKit

/// The capture sheet (V33 §6): rises over whatever is open, keyboard up,
/// cursor blinking. Done saves; so does swiping it away. Leaving the app
/// keeps it open with what it holds, written nowhere until saved (V46 §5.3).
struct CaptureSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    var entry: String
    var preset: CaptureDestination?

    @State private var destination: CaptureDestination = .today
    /// The chip to fall back to when *Remind me* closes without a time.
    @State private var beforeReminder: CaptureDestination = .today
    @State private var due: ReminderDue?
    @State private var choosingTime = false
    @State private var blocks: [Block] = []
    @State private var images: [ImageAttachment] = []
    @State private var choosingPhoto = false
    @State private var takingPicture = false
    @State private var handle = EditorHandle()
    @State private var finished = false
    @State private var initial: [Block] = []
    @State private var owner = UUID()

    private var isEmpty: Bool {
        blocks.allSatisfy { $0.kind == .blank } && images.isEmpty
    }

    private var hint: String {
        destination.hint(due: due, settings: model.session?.config.reminders ?? ReminderSettings(), today: .today(), now: .now())
    }

    private func choose(_ option: CaptureDestination) {
        UISelectionFeedbackGenerator().selectionChanged()
        guard option == .reminder else {
            destination = option
            return
        }
        if destination != .reminder {
            beforeReminder = destination
        }
        destination = .reminder
        choosingTime = true
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            SheetHeader(leading: "Cancel", title: entry == "idea" ? "New idea" : "New capture", trailing: "Done", trailingEnabled: !isEmpty) {
                finished = true
                dismiss()
            } onTrailing: {
                save()
                dismiss()
            }
            // Where it goes sits right above the words, not down an empty
            // sheet away from them (council round 3).
            HStack(spacing: 8) {
                ForEach(CaptureDestination.allCases, id: \.self) { option in
                    let chosen = destination == option
                    Button {
                        choose(option)
                    } label: {
                        Text(option == .reminder ? (due?.chipText(today: .today()) ?? option.title) : option.title)
                            .font(.system(size: 14, weight: .medium))
                            .foregroundStyle(chosen ? Theme.amber : Theme.muted)
                            .lineLimit(1)
                            .minimumScaleFactor(0.85)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                            // One box for every destination, so the gaps stay
                            // equal whichever is lit and the unlit ones read
                            // as choices, not a caption: an outline, and the
                            // keyboard bar's lit state for the chosen one
                            // (council round 6).
                            .background(chosen ? Theme.amberSoft : .clear, in: Capsule())
                            // Drawn inside the edge, a full point on whole
                            // pixels: a centred stroke split across two
                            // pixels came out fainter than the section rules
                            // it matches (council round 7).
                            .overlay(Capsule().strokeBorder(chosen ? .clear : Theme.rule, lineWidth: 1))
                            .frame(minHeight: 44)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityAddTraits(chosen ? .isSelected : [])
                }
            }
            // The hint sits right on the words it describes, nearer them than
            // the capsules, so the two read as one group; a two-line hint
            // moves the words down rather than every hint reserving an
            // empty second line between them (council round 9).
            VStack(alignment: .leading, spacing: 2) {
                Text(hint)
                    .font(.system(size: 13))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
                RichTextEditor(initial: initial, handle: handle, placeholder: "What's on your mind?", fontSize: 19) { query in
                    model.session?.noteTitles(matching: query) ?? []
                } onChange: { blocks = $0 } onPhoto: {
                    if images.count < AttachmentStrip.limit { choosingPhoto = true }
                } onCamera: {
                    if images.count < AttachmentStrip.limit { takingPicture = true }
                }
                .id(initial.isEmpty ? 0 : 1)
                .frame(maxHeight: .infinity)
            }
            .animation(.snappy, value: hint)

            AttachmentStrip(images: $images, choosingPhoto: $choosingPhoto, takingPicture: $takingPicture)
        }
        .padding(.horizontal, 22)
        .sheet(isPresented: $choosingTime, onDismiss: {
            // Closed without a time: the capture goes where it was going.
            if due == nil {
                destination = beforeReminder
            }
        }) {
            RemindMeSheet(subject: "", initial: due) { due = $0 }
                .presentationDetents([.height(360)])
                .presentationBackground(Theme.surface)
                .presentationCornerRadius(26)
                .preferredColorScheme(model.appearance.scheme)
        }
        .onAppear {
            destination = preset ?? model.chip(for: entry)
            if let draft = model.takeRestoredDraft() {
                restore(draft)
            }
            model.setLeaving(owner) { LiveEditor(cursor: handle.cursor, draft: draft()) }
        }
        .onDisappear {
            model.clearLeaving(owner)
            save()
        }
    }

    private func draft() -> ResumePoint.Draft {
        var draft = ResumePoint.Draft()
        let live = handle.blocks
        draft.markdown = EditorDocument(blocks: live.isEmpty ? blocks : live).lines().joined(separator: "\n")
        draft.destination = destination
        draft.due = due?.description
        draft.images = images
        return draft
    }

    private func restore(_ draft: ResumePoint.Draft) {
        initial = Blocks.parse(draft.markdown).filter { $0.kind != .blank }
        blocks = initial
        destination = draft.destination ?? destination
        due = draft.due.flatMap(ReminderDue.init)
        if destination == .reminder, due == nil {
            destination = beforeReminder
        }
        images = draft.images
    }

    private func save() {
        guard !finished else { return }
        finished = true
        guard !isEmpty else { return }
        // A reminder with no time yet is not a reminder: it goes where the
        // capture was going before the chip was touched.
        let target = destination == .reminder && due == nil ? beforeReminder : destination
        model.saveCapture(blocks: blocks, destination: target, images: images, due: due, entry: entry)
    }
}

