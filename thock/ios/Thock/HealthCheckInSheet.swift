import SwiftUI
import ThockKit

/// The bedtime check-in (V59 §11.2): anything unusual, then what was had
/// and taken, and a note. The same two steps as the desk's sheet, drawn
/// from the phone's copy of `health/check-in.md` and `health/medications.md`.
struct HealthCheckInSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    let day: VaultDay
    let stepTwo: Bool
    @State private var form: HealthCheckInForm?
    /// The day's answer when the form was filled in, to notice one that
    /// arrived from the desk while the sheet was open.
    @State private var loadedEntry: HealthEntry?
    @State private var error: String?
    @State private var connecting = false
    @State private var healthError: String?

    private var when: String {
        let today = model.session?.checkInDay() ?? .today()
        if day == today { return "today" }
        if day.adding(days: 1) == today { return "yesterday" }
        return "on " + day.formatted("dddd, MMM D")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SheetHeader(leading: form?.step == .hadAndTook && !stepTwo ? "Back" : "Cancel", title: form?.step == .hadAndTook ? "2 of 2" : "1 of 2",
                        trailing: form?.step == .hadAndTook ? "Save" : "Next", trailingEnabled: form != nil,
                        onLeading: back, onTrailing: next)
                .padding(.bottom, 8)
            if let form {
                ScrollView {
                    VStack(alignment: .leading, spacing: 18) {
                        Text(form.step == .symptoms ? "Anything unusual \(when)?" : "What did you have and take?")
                            .font(Theme.serif(26, style: .title2))
                            .foregroundStyle(Theme.ink)
                        if form.step == .symptoms {
                            Button("No, nothing unusual") {
                                self.form?.answerNothingUnusual()
                            }
                            .font(.system(size: 16, weight: .semibold))
                            .foregroundStyle(Theme.amber)
                            rows(form.symptoms.map { ($0.key, $0.label) }, ticked: form.tickedSymptoms) { self.form?.toggleSymptom($0) }
                        } else {
                            rows(form.exposures.map { ($0.key, $0.label) }, ticked: form.tickedExposures) { self.form?.toggleExposure($0) }
                            rows(form.medications.map { ($0.key, "\($0.name) taken") }, ticked: form.tickedMedications) { self.form?.toggleMedication($0) }
                        }
                        TextField("A note, if you want one", text: Binding(get: { self.form?.note ?? "" }, set: { self.form?.note = $0 }))
                            .font(.system(size: 16))
                            .foregroundStyle(Theme.ink)
                            .padding(.vertical, 11)
                            .padding(.horizontal, 14)
                            .background(Theme.ground, in: RoundedRectangle(cornerRadius: 12))
                            .overlay(RoundedRectangle(cornerRadius: 12).stroke(Theme.rule, lineWidth: 1))
                            .submitLabel(form.step == .hadAndTook ? .done : .next)
                            .onSubmit(next)
                        if let error {
                            Text(error)
                                .font(.system(size: 14))
                                .foregroundStyle(Theme.warn)

                        }
                        footer
                    }
                    .padding(.bottom, 24)
                }
            } else {
                Text("The Health Routine isn't on this phone. Turn it on at your desk.")
                    .font(.system(size: 16))
                    .foregroundStyle(Theme.dim)
                    .padding(.top, 12)
                Spacer()
            }
        }
        .padding(.horizontal, 20)
        .onChange(of: error) { _, text in
            // Said each time it changes, not only when it first appears.
            if let text { UIAccessibility.post(notification: .announcement, argument: text) }
        }
        .onAppear {
            guard form == nil else { return }
            load(step: stepTwo ? .hadAndTook : .symptoms)
        }
    }

    /// "Add sleep and exercise from Health": once, where Health exists.
    @ViewBuilder private var footer: some View {
        if model.healthAvailable, !model.healthAsked {
            VStack(alignment: .leading, spacing: 4) {
                Hairline()
                Button {
                    connecting = true
                    Task {
                        healthError = await model.connectHealth()
                        connecting = false
                    }
                } label: {
                    Text("Add sleep and exercise from Health")
                        .font(.system(size: 15, weight: .medium))
                        .foregroundStyle(Theme.amber)
                }
                .disabled(connecting)
                .padding(.top, 8)
                Text(healthError ?? "Thock reads your nights, workouts and daily figures into your notes. It never writes to Health.")
                    .font(.system(size: 13))
                    .foregroundStyle(healthError == nil ? Theme.dim : Theme.warn)
            }
        }
    }

    private func rows(_ items: [(key: String, label: String)], ticked: Set<String>, toggle: @escaping (String) -> Void) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(items, id: \.key) { item in
                Button {
                    toggle(item.key)
                } label: {
                    HStack(spacing: 12) {
                        Image(systemName: ticked.contains(item.key) ? "checkmark.circle.fill" : "circle")
                            .font(.system(size: 20))
                            .foregroundStyle(ticked.contains(item.key) ? Theme.amber : Theme.dim)
                            .accessibilityHidden(true)
                        Text(item.label)
                            .font(.system(size: 17))
                            .foregroundStyle(Theme.ink)
                        Spacer()
                    }
                    .padding(.vertical, 10)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(ticked.contains(item.key) ? .isSelected : [])
            }
        }
    }

    private func load(step: HealthCheckInForm.Step) {
        guard let session = model.session, var loaded = session.checkInForm(day: day) else { return }
        loaded.step = step
        loadedEntry = session.healthEntry(day)
        form = loaded
    }

    private func back() {
        if form?.step == .hadAndTook, !stepTwo {
            form?.step = .symptoms
        } else {
            dismiss()
        }
    }

    private func next() {
        guard let form else { return }
        if form.step == .symptoms {
            self.form?.step = .hadAndTook
            return
        }
        guard let session = model.session else { return }
        if session.healthEntry(day) != loadedEntry {
            // Saving would replace an answer the person hasn't seen.
            load(step: .symptoms)
            error = "This day was answered from your desk while this was open. Here is that answer; change it or save it again."
            return
        }
        do {
            try session.saveCheckIn(form.entry(answered: LocalMinute(Date())), day: day)
            model.checkInSaved()
            dismiss()
        } catch let placement as HealthPlacementError {
            error = "Couldn't save the check-in: \(placement)."
        } catch VaultSessionError.readOnly {
            error = "This phone is read-only until Thock Plus is renewed."
        } catch {
            self.error = "Couldn't save the check-in. Try again."
        }
    }
}

/// The check-in on the Today canvas (V59 §11.2): from bedtime until
/// answered, and the missed day once.
struct HealthRowOnToday: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let _ = model.revision
        if let offer = model.session?.checkInOffer() {
            Button {
                if offer.kind == .missed {
                    model.session?.dismissMissedCheckIn(offer.day)
                }
                model.openCheckIn(day: offer.day)
            } label: {
                VStack(alignment: .leading, spacing: 0) {
                    Hairline()
                    HStack(alignment: .firstTextBaseline) {
                        Text("CHECK-IN")
                            .font(Theme.label())
                            .tracking(1.1)
                            .foregroundStyle(Theme.dim)
                        Spacer()
                        Text(offer.kind == .tonight ? "How was today?" : "Check in for yesterday?")
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(Theme.amber)
                        Image(systemName: "chevron.right")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(Theme.dim)
                    }
                    .padding(.top, 10)
                    .padding(.bottom, 2)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .contextMenu {
                if offer.kind == .missed {
                    Button("Not now") {
                        model.session?.dismissMissedCheckIn(offer.day)
                        model.revision += 1
                    }
                }
            }
            .accessibilityLabel(offer.kind == .tonight ? "Check-in, how was today?" : "Check in for yesterday")
        }
    }
}

/// The five energy levels as large buttons (V63 §10): one tap writes. Used
/// by the picker sheet and the Today row.
struct EnergyButtons: View {
    var height: CGFloat
    var answer: (Int) -> Void

    var body: some View {
        HStack(spacing: 10) {
            ForEach(Array(Health.energyLevels), id: \.self) { level in
                Button {
                    answer(level)
                } label: {
                    Text(String(level))
                        .font(.system(size: height > 50 ? 26 : 17, weight: .semibold))
                        .foregroundStyle(Theme.ink)
                        .frame(maxWidth: .infinity, minHeight: height)
                        .background(Theme.ground, in: RoundedRectangle(cornerRadius: 12))
                        .overlay(RoundedRectangle(cornerRadius: 12).stroke(Theme.rule, lineWidth: 1))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(Self.label(level))
            }
        }
    }

    static func label(_ level: Int) -> String {
        switch level {
        case 1: return "1, drained"
        case 5: return "5, full"
        default: return String(level)
        }
    }
}

/// The energy picker (V63 §10), behind a tap on the notification.
struct EnergySheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(spacing: 10) {
                Capsule().fill(Theme.rule).frame(width: 44, height: 5)
                HStack {
                    Button("Cancel") { dismiss() }
                        .font(.system(size: 17))
                        .foregroundStyle(Theme.dim)
                    Spacer()
                }
            }
            .padding(.top, 8)
            Text("How's your energy?")
                .font(Theme.serif(26, style: .title2))
                .foregroundStyle(Theme.ink)
            EnergyButtons(height: 64) { level in
                if model.logEnergy(level: level) {
                    dismiss()
                }
            }
            HStack {
                Text("Drained")
                Spacer()
                Text("Full")
            }
            .font(.system(size: 13))
            .foregroundStyle(Theme.dim)
            .accessibilityHidden(true)
            Spacer()
        }
        .padding(.horizontal, 20)
    }
}

/// The energy prompt on the Today canvas (V63 §10): while a slot is open and
/// unanswered in the phone's copy, the five levels inline. Also the way in
/// when notifications are denied.
struct EnergyRowOnToday: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let _ = model.revision
        // Only with an `Energy:` line: the timeline is a view even when it
        // draws nothing, and the canvas would space around it.
        if model.session?.energyAlerts().isEmpty == false {
            row
        }
    }

    private var row: some View {
        // Redrawn each minute: a slot opens and closes without a store change.
        TimelineView(.everyMinute) { context in
            let _ = model.revision
            if model.session?.openEnergySlot(now: context.date) != nil {
                VStack(alignment: .leading, spacing: 8) {
                    Hairline()
                    HStack(alignment: .firstTextBaseline) {
                        Text("ENERGY")
                            .font(Theme.label())
                            .tracking(1.1)
                            .foregroundStyle(Theme.dim)
                        Spacer()
                        Text("How's your energy?")
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(Theme.amber)
                    }
                    .padding(.top, 10)
                    EnergyButtons(height: 40) { model.logEnergy(level: $0) }
                        .padding(.bottom, 2)
                }
                .accessibilityElement(children: .contain)
                .accessibilityLabel("Energy, how's your energy?")
            }
        }
    }
}
