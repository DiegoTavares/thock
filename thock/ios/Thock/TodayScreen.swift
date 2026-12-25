import SwiftUI
import ThockKit

/// The home screen is today's note, drawn as cards from the note's own
/// sections, with the compose dock always present (V33 §5).
struct TodayScreen: View {
    @Environment(AppModel.self) private var model

    private var days: [VaultDay] {
        VaultDay.pages(around: model.dayPagesAnchor, today: .today())
    }

    private var weeks: [VaultWeek] {
        VaultWeek.pages(around: model.weekPagesAnchor, current: .current())
    }

    var body: some View {
        @Bindable var model = model
        VStack(spacing: 0) {
            if model.isUnlocked, model.showingBacklog {
                BacklogScreen()
            } else if model.isUnlocked, model.showingReminders {
                RemindersScreen()
            } else if model.isUnlocked {
                Group {
                    if model.showingWeek {
                        TabView(selection: $model.selectedWeek) {
                            ForEach(weeks, id: \.self) { week in
                                WeekCanvas(week: week)
                                    .tag(week)
                            }
                        }
                    } else {
                        TabView(selection: $model.selectedDay) {
                            ForEach(days, id: \.self) { day in
                                DayCanvas(day: day)
                                    .tag(day)
                            }
                        }
                    }
                }
                .tabViewStyle(.page(indexDisplayMode: .never))
            } else {
                LockedView()
            }
            if model.showingBacklog || model.showingReminders, model.isUnlocked {
                EmptyView()
            } else if model.syncState == .disconnected {
                NoticeBar(text: "This phone is no longer connected to your desk.", action: "Connect again") {
                    Task { await model.disconnect() }
                }
            } else if model.isReadOnly {
                NoticeBar(text: "Thock Plus has ended, so this phone is read-only.", action: "Renew Thock Plus") {
                    if let url = URL(string: "https://thethock.com") {
                        UIApplication.shared.open(url)
                    }
                }
            } else if !model.isEditingNote {
                ComposeDock()
            }
        }
        .background(Theme.ground)
        .sheet(item: $model.lineSheet) { sheet in
            Group {
                switch sheet.kind {
                case .time:
                    SetTimeSheet(item: sheet.item, note: sheet.note)
                case .remind:
                    RemindMeSheet(subject: Inline.plainText(sheet.item.label), initial: sheet.item.reminder?.due,
                                  title: sheet.item.reminder?.token == nil && sheet.item.reminder?.id == nil ? "Remind me" : "Reschedule") { due in
                        model.remindMe(sheet.item, note: sheet.note, due: due)
                    }
                }
            }
            .presentationDetents([.height(360)])
            .presentationBackground(Theme.surface)
            .presentationCornerRadius(26)
            .preferredColorScheme(model.appearance.scheme)
        }
    }
}

struct YouButton: View {
    @Environment(AppModel.self) private var model

    /// Centred on the title's first line, level with its chevron, not
    /// floating between the eyebrow and the title (council round 7): the
    /// header's top padding, the eyebrow's line and spacing, then half the
    /// title's line, less half the 44 pt target.
    @MainActor static var top: CGFloat {
        let eyebrow = UIFont.systemFont(ofSize: 12, weight: .semibold).lineHeight
        return max(0, 14 + eyebrow + 4 + NoteHeader.titleRowHeight / 2 - 22)
    }

    var body: some View {
        Button {
            model.sheet = .you
        } label: {
            Image(systemName: "ellipsis")
                .font(.system(size: 20, weight: .bold))
                .foregroundStyle(Theme.muted)
                .frame(width: 44, height: 44)
                .overlay(alignment: .topTrailing) {
                    if model.waitingForDesk > 0 {
                        Circle().fill(Theme.amber).frame(width: 7, height: 7).offset(x: -8, y: 10)
                    }
                }
        }
        .padding(.trailing, 10)
        .padding(.top, Self.top)
        .accessibilityLabel(model.waitingForDesk > 0 ? "You, \(model.waitingForDesk) waiting for the desk" : "You")
    }
}

struct LockedView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(spacing: 14) {
            Spacer()
            Text("Thock")
                .font(Theme.serif(40, style: .largeTitle))
                .foregroundStyle(Theme.ink)
            Text("Your notes are waiting behind Face ID.\nYou can still write something down.")
                .font(.system(size: 16))
                .foregroundStyle(Theme.muted)
                .multilineTextAlignment(.center)
            Button("Show my notes") {
                Task { await model.unlock() }
            }
            .font(.system(size: 17, weight: .semibold))
            .foregroundStyle(Theme.amber)
            .padding(.top, 6)
            Spacer()
        }
        .frame(maxWidth: .infinity)
        .padding(.horizontal, 32)
    }
}

struct NoticeBar: View {
    var text: String
    var action: String
    var onAction: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            Hairline()
            VStack(alignment: .leading, spacing: 6) {
                Text(text)
                    .font(.system(size: 15))
                    .foregroundStyle(Theme.muted)
                Button(action, action: onAction)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Theme.amber)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 20)
            .padding(.vertical, 14)
        }
        .background(Theme.surface)
    }
}

/// The compose dock is one sentence whose nouns open their capture (V33 §5).
/// Tapping anywhere else on it opens the plain capture sheet. It offers what
/// the note above does not: the note is where the day is written, so the
/// dock names no journal (council round 1).
struct ComposeDock: View {
    @Environment(AppModel.self) private var model
    /// About half a line: a row above the dock is either clear or clearly
    /// clipped, never dimmed whole so a live task looks disabled (council
    /// round 7).
    static let fade: CGFloat = 12

    /// The field reaches into the home indicator's band (the window's inset,
    /// which leaves the keyboard out), so it has about as much room below it
    /// as above instead of floating over an empty strip.
    private var bottomPadding: CGFloat {
        let inset = UIApplication.shared.connectedScenes
            .compactMap { ($0 as? UIWindowScene)?.keyWindow?.safeAreaInsets.bottom }
            .first ?? 0
        return inset > 0 ? min(0, 20 - inset) : 12
    }

    var body: some View {
        VStack(spacing: 0) {
            WordFlow(spacing: 4.5, lineSpacing: 2) {
                glue("Capture an")
                word("idea", then: ",") { model.open(.idea) }
                glue("save a")
                word("clip", then: ",", size: 15) { model.open(.clip) }
                glue("or")
                word("ask", then: ".", size: 20, accent: true) { model.open(.ask) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 18)
            .padding(.vertical, 11)
            .background(Theme.ground, in: RoundedRectangle(cornerRadius: 24))
            .overlay(RoundedRectangle(cornerRadius: 24).stroke(Theme.rule, lineWidth: 1))
            .contentShape(RoundedRectangle(cornerRadius: 24))
            .onTapGesture { model.sheet = .capture(entry: "dock", preset: nil) }
            .accessibilityElement(children: .contain)
            .padding(.horizontal, 18)
            .padding(.top, 12)
            .padding(.bottom, bottomPadding)
        }
        // The pill's outline is its only edge: no rule, no tinted bar
        // (council round 4). The ground keeps the note from showing through,
        // and a short fade above lets the note's last line go under it
        // instead of being cut at the pill (council round 5). The note's
        // bottom inset scrolls its last line clear of it.
        .background(Theme.ground.ignoresSafeArea(edges: .bottom))
        .overlay(alignment: .top) {
            LinearGradient(colors: [Theme.ground.opacity(0), Theme.ground], startPoint: .top, endPoint: .bottom)
                .frame(height: Self.fade)
                .offset(y: -Self.fade)
                .allowsHitTesting(false)
                .accessibilityHidden(true)
        }
    }

    private func glue(_ text: String) -> some View {
        ForEach(text.split(separator: " ").map(String.init), id: \.self) { piece in
            Text(piece)
                .font(Theme.serif(17))
                .foregroundStyle(Theme.muted)
                .accessibilityHidden(true)
        }
    }

    private func word(
        _ title: String,
        then punctuation: String = "",
        size: CGFloat = 17,
        accent: Bool = false,
        perform: @escaping () -> Void
    ) -> some View {
        HStack(spacing: 0) {
            Button(action: perform) {
                Text(title)
                    .font(Theme.serif(size, weight: 600, italic: accent))
                    .foregroundStyle(accent ? Theme.amber : Theme.ink)
                    .underline(color: Theme.amber)
                    // A word is a small target; grow what takes the tap, not the line.
                    .padding(.vertical, 10)
                    .padding(.horizontal, 4)
                    .contentShape(Rectangle())
                    .padding(.vertical, -10)
                    .padding(.horizontal, -4)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(title.capitalized)
            Text(punctuation)
                .font(Theme.serif(17))
                .foregroundStyle(Theme.muted)
                .accessibilityHidden(true)
        }
    }
}

/// Lays its children out left to right like words in a line of text, on a
/// shared baseline, wrapping to a new line when the next one doesn't fit.
struct WordFlow: Layout {
    var spacing: CGFloat
    var lineSpacing: CGFloat

    private struct Line {
        var indices: [Int] = []
        var width: CGFloat = 0
        var ascent: CGFloat = 0
        var descent: CGFloat = 0
        var height: CGFloat { ascent + descent }
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let lines = lines(for: subviews, width: proposal.width ?? .infinity)
        let height = lines.map(\.height).reduce(0, +) + lineSpacing * CGFloat(max(lines.count - 1, 0))
        return CGSize(width: lines.map(\.width).max() ?? 0, height: height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for line in lines(for: subviews, width: bounds.width) {
            var x = bounds.minX
            for index in line.indices {
                let dimensions = subviews[index].dimensions(in: .unspecified)
                let top = y + line.ascent - dimensions[.firstTextBaseline]
                subviews[index].place(
                    at: CGPoint(x: x, y: top),
                    proposal: ProposedViewSize(width: dimensions.width, height: dimensions.height)
                )
                x += dimensions.width + spacing
            }
            y += line.height + lineSpacing
        }
    }

    private func lines(for subviews: Subviews, width: CGFloat) -> [Line] {
        var lines: [Line] = []
        var line = Line()
        for index in subviews.indices {
            let dimensions = subviews[index].dimensions(in: .unspecified)
            if !line.indices.isEmpty, line.width + spacing + dimensions.width > width {
                lines.append(line)
                line = Line()
            }
            let baseline = dimensions[.firstTextBaseline]
            line.width += line.indices.isEmpty ? dimensions.width : spacing + dimensions.width
            line.ascent = max(line.ascent, baseline)
            line.descent = max(line.descent, dimensions.height - baseline)
            line.indices.append(index)
        }
        if !line.indices.isEmpty {
            lines.append(line)
        }
        return lines
    }
}

/// One day: its note as one document under the header (V64).
struct DayCanvas: View {
    @Environment(AppModel.self) private var model
    var day: VaultDay

    /// A day before the oldest note the phone holds is one sync has not
    /// brought down yet, not one that was never written (V37 §11 #7).
    private var emptyText: String {
        if let oldest = model.session?.oldestDay(), day < oldest { return "Not on this phone yet." }
        return "No note for this day."
    }

    var body: some View {
        let _ = model.revision
        if model.session?.editorText(.day(day)) != nil {
            NoteEditorView(note: .day(day), header: DayHeader(day: day))
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    DayHeader(day: day)
                    // The editor's margins, so the empty state lines up with
                    // the header.
                    Hairline()
                        .padding(.horizontal, 22)
                    Text(emptyText)
                        .font(.system(size: 16))
                        .foregroundStyle(Theme.dim)
                        .padding(.horizontal, 22)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.bottom, 28)
            }
        }
    }
}

/// The day's eyebrow and title, and the chips to the places that are not
/// the note (V64 §3), the same on every day; on another day the way back
/// to today ends them.
struct DayHeader: View {
    var day: VaultDay

    private var eyebrow: String {
        let offset = VaultDay.today().days(until: day)
        let name: String
        switch offset {
        case 0: name = "Today"
        case -1: name = "Yesterday"
        case 1: name = "Tomorrow"
        default: name = offset < 0 ? "\(-offset) days ago" : "In \(offset) days"
        }
        return "\(name) · week \(day.isoWeek)"
    }

    var body: some View {
        // The chips' and the link's 44 pt targets reach up into the title's
        // spacing, so the first rule sits as far under them as under the
        // title (council round 2).
        VStack(alignment: .leading, spacing: -10) {
            NoteHeader(eyebrow: eyebrow, title: day.formatted("dddd, MMMM D"))
                .padding(.horizontal, 22)
            TodayChips(showsToday: day != .today())
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        // Part of the header, so it scrolls away with the date instead of
        // floating over the note's lines (V64 §3).
        .overlay(alignment: .topTrailing) { YouButton() }
    }
}

/// The eyebrow and the title in Petrona, and the door to the calendar
/// (V37 §4.1): the same header on a day and on a week.
struct NoteHeader: View {
    @Environment(AppModel.self) private var model
    var eyebrow: String
    var title: String

    var body: some View {
        Button {
            model.openCalendar()
        } label: {
            VStack(alignment: .leading, spacing: 4) {
                Text(eyebrow.uppercased())
                    .font(Theme.label())
                    .tracking(0.9)
                    .foregroundStyle(Theme.muted)
                // One size on every day: the largest at which the longest
                // weekday and month fit, so the header never hops between
                // days (council round 9). Only a large text size makes it
                // smaller still, then wrap. The chevron is part of the
                // text, held to the last word by a no-break space, so a
                // title that still wraps carries it.
                ViewThatFits(in: .horizontal) {
                    sizedTitle(27)
                    sizedTitle(25)
                    sizedTitle(23)
                    sizedTitle(21)
                    titleText(title, size: 27)
                }
                // A fixed row, so the chips under it sit at the same height
                // whatever size the title takes.
                .frame(minHeight: Self.titleRowHeight, alignment: .leading)
                // The chevron stays at least 24 pt clear of the "•••" level
                // with this line, so the two never read as one cluster: the
                // dots' glyph starts about 22 pt inside the margin. The title
                // steps down a size rather than crowd them (council round 8).
                .padding(.trailing, 46)
            }
            // The whole date line, margin to margin, is the target, not
            // only the words and the chevron (council round 4).
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.top, 14)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
        .accessibilityHint("Opens the calendar")
    }

    /// The line the title's row always takes, the largest title's.
    @MainActor static var titleRowHeight: CGFloat {
        Theme.serifUI(27, style: .title1).lineHeight
    }

    /// The widest dates a header can show, so every title takes the size
    /// the widest one fits at.
    private static let widestTitles = ["Wednesday, September 28", "Wednesday, September 30", "Wednesday, December 28"]

    private func sizedTitle(_ size: CGFloat) -> some View {
        ZStack(alignment: .leading) {
            ForEach(Self.widestTitles, id: \.self) { widest in
                titleText(widest, size: size).hidden()
            }
            titleText(title, size: size)
        }
        .lineLimit(1)
    }

    private func titleText(_ title: String, size: CGFloat) -> Text {
        let chevron = Text(Image(systemName: "chevron.down"))
            .font(.system(size: 15, weight: .semibold))
            .foregroundStyle(Theme.muted)
        return Text("\(Text(title).foregroundStyle(Theme.ink))\u{00A0}\u{00A0}\(chevron)")
            .font(Theme.serif(size, style: .title1))
    }
}

/// One week: the header, the day strip, and the weekly note as one
/// document (V37 §5, V64).
struct WeekCanvas: View {
    @Environment(AppModel.self) private var model
    var week: VaultWeek

    var body: some View {
        let _ = model.revision
        if model.session?.editorText(.week(week)) != nil {
            NoteEditorView(note: .week(week), header: WeekHeader(week: week))
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    WeekHeader(week: week)
                    Hairline().padding(.horizontal, 22)
                    Text("No note for this week.")
                        .font(.system(size: 16))
                        .foregroundStyle(Theme.dim)
                        .padding(.horizontal, 22)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }
}

struct WeekHeader: View {
    var week: VaultWeek

    private var eyebrow: String {
        let offset = VaultWeek.current().weeks(until: week)
        let name: String
        switch offset {
        case 0: name = "This week"
        case -1: name = "Last week"
        case 1: name = "Next week"
        default: name = offset < 0 ? "\(-offset) weeks ago" : "In \(offset) weeks"
        }
        let monday = week.monday
        let sunday = week.sunday
        let range = monday.month == sunday.month
            ? "\(monday.formatted("MMM D")) – \(sunday.formatted("D"))"
            : "\(monday.formatted("MMM D")) – \(sunday.formatted("MMM D"))"
        return "\(name) · \(range)"
    }

    var body: some View {
        // The day's chip row, so the inbox, the backlog and the reminders
        // are a tap away from the week too (council round 5), as close under
        // the day strip as under a day's title (council round 6).
        VStack(alignment: .leading, spacing: -10) {
            VStack(alignment: .leading, spacing: 14) {
                NoteHeader(eyebrow: eyebrow, title: "Week \(week.week)")
                DayStrip(week: week)
            }
            .padding(.horizontal, 22)
            TodayChips(showsToday: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        // Over the full width, as on the day, so it keeps the same inset.
        .frame(maxWidth: .infinity)
        .overlay(alignment: .topTrailing) { YouButton() }
    }
}

/// Monday to Sunday under the week's title; a tap jumps to that day's
/// canvas. Today is amber, a day without a note is dim.
struct DayStrip: View {
    @Environment(AppModel.self) private var model
    var week: VaultWeek

    var body: some View {
        let today = VaultDay.today()
        let written = model.session?.daysWithNotes(in: VaultMonth(week.monday)).union(model.session?.daysWithNotes(in: VaultMonth(week.sunday)) ?? []) ?? []
        HStack(spacing: 0) {
            ForEach(week.days, id: \.self) { day in
                let isToday = day == today
                let hasNote = written.contains(day)
                Button {
                    model.go(to: day)
                } label: {
                    VStack(spacing: 2) {
                        Text(String(day.weekdayName.prefix(1)))
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(Theme.dim)
                        Text("\(day.day)")
                            .font(Theme.serif(17, style: .body))
                            .foregroundStyle(isToday ? Theme.amber : (hasNote ? Theme.ink : Theme.dim))
                        Circle()
                            .fill(hasNote ? Theme.cal : .clear)
                            .frame(width: 4, height: 4)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 4)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("\(day.weekdayName) \(day.day)\(isToday ? ", today" : "")\(hasNote ? ", has a note" : "")")
            }
        }
    }
}

/// The places that are not the note, in one row under every note's title
/// (V64 §3): a name and one count each, quiet beside the note. Away from
/// today, the way back ends the row. The row fades at the edge when it
/// runs past it.
struct TodayChips: View {
    @Environment(AppModel.self) private var model
    var showsToday = false

    var body: some View {
        let _ = model.revision
        ScrollView(.horizontal, showsIndicators: false) {
            // No spacing: each target reaches halfway to the next, so a tap
            // between two words lands on one of them (council round 5).
            HStack(spacing: 0) {
                if let offer = model.session?.checkInOffer() {
                    let value = offer.kind == .tonight ? "tonight" : "yesterday"
                    Chip(title: "Check-in", value: value, tone: Theme.amber, spoken: offer.kind == .tonight ? "How was today?" : "Yesterday?") {
                        if offer.kind == .missed {
                            model.session?.dismissMissedCheckIn(offer.day)
                        }
                        model.openCheckIn(day: offer.day)
                    }
                }
                EnergyChip()
                let waiting = model.store?.waitingInboxNotes().count ?? 0
                Chip(title: "Inbox", value: waiting == 0 ? nil : "\(waiting)", tone: Theme.amber, spoken: waiting == 0 ? nil : "\(waiting) waiting") {
                    model.sheet = .receipts
                }
                let backlog = model.session?.backlog()
                let soon = backlog.map { $0.soon.exists ? $0.soon.openCount : 0 } ?? 0
                Chip(title: "Backlog", value: soon == 0 ? nil : "\(soon)", tone: Theme.amber,
                     spoken: backlog.map { BacklogScreen.counts($0) }) {
                    model.openBacklog()
                }
                let reminders = model.session.map { session in
                    let index = session.reminderIndex()
                    let dateOnlyAt = session.config.reminders.dateOnlyAt
                    return (
                        overdue: index.reminders(in: .overdue, today: .today(), dateOnlyAt: dateOnlyAt).count,
                        due: index.reminders(in: .today, today: .today(), dateOnlyAt: dateOnlyAt).count
                    )
                }
                let overdue = reminders?.overdue ?? 0
                let due = reminders?.due ?? 0
                Chip(title: "Reminders",
                     value: overdue > 0 ? "\(overdue) overdue" : (due > 0 ? "\(due)" : nil),
                     tone: overdue > 0 ? Theme.warn : Theme.amber,
                     spoken: overdue > 0 || due > 0 ? [overdue > 0 ? "\(overdue) overdue" : nil, due > 0 ? "\(due) today" : nil].compactMap { $0 }.joined(separator: ", ") : "nothing due") {
                    model.openReminders()
                }
                // Last, so the other chips keep their places on every note.
                // It goes back, so it leads with the Backlog's back chevron
                // and opens no list (council rounds 6 and 7).
                if showsToday {
                    Chip(title: "Today", value: nil, tone: Theme.amber, titleTone: Theme.amber, spoken: nil, opensList: false, goesBack: true) {
                        model.go(to: .today())
                    }
                }
            }
            .padding(.horizontal, 13)
        }
        .mask {
            HStack(spacing: 0) {
                Rectangle()
                LinearGradient(colors: [.black, .clear], startPoint: .leading, endPoint: .trailing)
                    .frame(width: 28)
            }
        }
    }
}

/// While an energy slot is open (V63 §10), the way to the five levels.
struct EnergyChip: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if model.session?.energyAlerts().isEmpty == false {
            TimelineView(.everyMinute) { context in
                let _ = model.revision
                if model.session?.openEnergySlot(now: context.date) != nil {
                    Chip(title: "Energy", value: "now", tone: Theme.amber, spoken: "How is it?") {
                        model.sheet = .energy
                    }
                }
            }
        }
    }
}

struct Chip: View {
    var title: String
    var value: String?
    var tone: Color
    /// Amber for the one chip that is an action, the way back to today.
    var titleTone: Color = Theme.muted
    /// What VoiceOver says after the title, when the count alone is terse.
    var spoken: String?
    /// The chevron, for a chip that opens a list; the way back has none.
    var opensList = true
    /// A leading back chevron, so the way back never reads as a status.
    var goesBack = false
    var action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(alignment: .firstTextBaseline, spacing: 5) {
                if goesBack {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(titleTone)
                        .padding(.trailing, -1)
                }
                Text(title)
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(titleTone)
                if let value {
                    Text(value)
                        .font(.system(size: 14, weight: .semibold).monospacedDigit())
                        .foregroundStyle(tone)
                }
                // The one cue that it goes somewhere, still plain text.
                if opensList {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(Theme.dim)
                }
            }
            .padding(.horizontal, 9)
            // The words sit low in the target, which reaches up into the
            // title's spacing and down about halfway to the first rule, so a
            // near miss does not land in the note (council round 5).
            .padding(.bottom, 10)
            .frame(height: 50, alignment: .bottom)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel((spoken ?? value).map { "\(title), \($0)" } ?? title)
    }
}
