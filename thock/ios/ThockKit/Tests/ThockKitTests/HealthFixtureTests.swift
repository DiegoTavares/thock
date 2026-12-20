import XCTest
@testable import ThockKit

/// The V59 vectors: `tags.json` and `health.json`, bundled here and, when the
/// checkout has them, the desk's own copies.
extension SyncCoreFixtureTests {
    func vectorFiles(_ name: String) -> [[String: Any]] {
        Self.fixtureRoots().compactMap { root in
            let url = root.appendingPathComponent(name)
            guard let data = try? Data(contentsOf: url) else { return nil }
            return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
        }
    }

    func testTagVectors() throws {
        let files = vectorFiles("tags.json")
        XCTAssertFalse(files.isEmpty)
        for file in files {
            for vector in file["lines"] as? [[String: Any]] ?? [] {
                let line = try XCTUnwrap(vector["line"] as? String)
                let expected = (vector["tags"] as? [[String: String]] ?? []).map { [$0["tag"] ?? "", $0["source"] ?? ""] }
                let bytes = Array(line.utf8)
                let found = Tags.lineTags(line).map { [$0.tag, Bytes.string(bytes[$0.range])] }
                XCTAssertEqual(found, expected, "line_tags of \(line)")
            }
            for vector in file["notes"] as? [[String: Any]] ?? [] {
                let name = vector["name"] as? String ?? ""
                let daily = vector["daily"] as? [String: String] ?? [:]
                let notes = DailyNotes(dir: daily["dir"] ?? "daily", filename: daily["filename"] ?? "YYYY-MM-DD")
                let found = Tags.parseNote(try XCTUnwrap(vector["note"] as? String), path: try XCTUnwrap(vector["path"] as? String), daily: notes)
                let expected = vector["lines"] as? [[String: Any]] ?? []
                XCTAssertEqual(found.count, expected.count, "\(name): count")
                for (line, wanted) in zip(found, expected) {
                    XCTAssertEqual(line.line, wanted["line"] as? Int, "\(name): line")
                    XCTAssertEqual(line.tags, wanted["tags"] as? [String], "\(name): tags")
                    XCTAssertEqual(line.heading, wanted["heading"] as? String, "\(name): heading")
                    XCTAssertEqual(line.text, wanted["text"] as? String, "\(name): text")
                    XCTAssertEqual(line.date?.iso, wanted["date"] as? String, "\(name): date")
                }
            }
            for vector in file["queries"] as? [[String: Any]] ?? [] {
                let query = try XCTUnwrap(vector["query"] as? String)
                XCTAssertEqual(Tags.normalize(query), vector["normalized"] as? String, "normalize_tag of \(query)")
            }
            for vector in file["matches"] as? [[String: Any]] ?? [] {
                let tag = try XCTUnwrap(vector["tag"] as? String)
                let query = try XCTUnwrap(vector["query"] as? String)
                XCTAssertEqual(Tags.matches(tag, query: query), vector["matches"] as? Bool, "tag_matches(\(tag), \(query))")
            }
            for vector in file["line_dates"] as? [[String: Any]] ?? [] {
                let line = try XCTUnwrap(vector["line"] as? String)
                XCTAssertEqual(Tags.lineDate(line)?.iso, vector["date"] as? String, "line_date of \(line)")
            }
            for vector in file["front_matter_dates"] as? [[String: Any]] ?? [] {
                let note = try XCTUnwrap(vector["note"] as? String)
                XCTAssertEqual(Tags.frontMatterDate(note)?.iso, vector["date"] as? String, "front_matter_date of \(note)")
            }
        }
    }

    static func pairs(_ items: [CheckInItem]) -> [[String]] {
        items.map { [$0.label, $0.key] }
    }

    static func entry(_ value: Any?) -> HealthEntry? {
        guard let object = value as? [String: Any] else { return nil }
        var entry = HealthEntry()
        if let text = object["check_in"] as? String {
            entry.checkIn = text == "nothing unusual" ? .nothingUnusual : nil
        } else if let keys = object["check_in"] as? [String] {
            entry.checkIn = .symptoms(keys)
        }
        entry.had = object["had"] as? [String]
        entry.took = object["took"] as? [String]
        entry.note = object["note"] as? String
        entry.answered = (object["answered"] as? String).flatMap(LocalMinute.init)
        entry.other = object["other"] as? [String] ?? []
        return entry
    }

    static func minute(_ text: String?) -> LocalMinute? {
        text.flatMap(LocalMinute.init)
    }

    func testHealthVectors() throws {
        let files = vectorFiles("health.json")
        XCTAssertFalse(files.isEmpty)
        for file in files {
            for vector in file["keys"] as? [[String]] ?? [] {
                XCTAssertEqual(Health.key(vector[0]), vector[1], "health_key of \(vector[0])")
            }
            for vector in file["check_in"] as? [[String: Any]] ?? [] {
                let name = vector["name"] as? String ?? ""
                let definition = Health.parseCheckIn(try XCTUnwrap(vector["text"] as? String))
                let bedtime: String
                switch definition.bedtime {
                case .off: bedtime = "off"
                case .at(let time): bedtime = time.description
                }
                XCTAssertEqual(bedtime, vector["bedtime"] as? String, "\(name): bedtime")
                XCTAssertEqual(Self.pairs(definition.symptoms), vector["symptoms"] as? [[String]], "\(name): symptoms")
                XCTAssertEqual(Self.pairs(definition.exposures), vector["exposures"] as? [[String]], "\(name): exposures")
                XCTAssertEqual(definition.energy.map(\.description), vector["energy"] as? [String] ?? [], "\(name): energy")
            }
            for vector in file["medications"] as? [[String: Any]] ?? [] {
                let name = vector["name"] as? String ?? ""
                let found = Health.parseMedications(try XCTUnwrap(vector["text"] as? String))
                let expected = vector["medications"] as? [[String: Any]] ?? []
                XCTAssertEqual(found.count, expected.count, "\(name): count")
                for (medication, wanted) in zip(found, expected) {
                    XCTAssertEqual(medication.name, wanted["name"] as? String, "\(name): name")
                    XCTAssertEqual(medication.key, wanted["key"] as? String, "\(name): key")
                    XCTAssertEqual(medication.dose, wanted["dose"] as? String, "\(name): dose")
                    XCTAssertEqual(medication.since?.iso, wanted["since"] as? String, "\(name): since")
                    XCTAssertEqual(medication.until?.iso, wanted["until"] as? String, "\(name): until")
                    XCTAssertEqual(medication.other, wanted["other"] as? [[String]], "\(name): other")
                    let schedule: [String]
                    switch medication.schedule {
                    case .daily: schedule = ["daily"]
                    case .asNeeded: schedule = ["as needed"]
                    case .days(let days): schedule = days.map(\.short)
                    }
                    let wantedSchedule = wanted["schedule"] as? [String] ?? [wanted["schedule"] as? String ?? ""]
                    XCTAssertEqual(schedule, wantedSchedule, "\(name): schedule")
                }
            }
            for vector in file["expected"] as? [[String: Any]] ?? [] {
                let name = vector["name"] as? String ?? ""
                let day = try XCTUnwrap(VaultDay(iso: vector["day"] as? String ?? ""))
                let medications = Health.parseMedications(try XCTUnwrap(vector["text"] as? String))
                XCTAssertEqual(medications.filter { $0.isActive(on: day) }.map(\.key), vector["active"] as? [String], "\(name): active")
                XCTAssertEqual(medications.filter { $0.isExpected(on: day) }.map(\.key), vector["expected"] as? [String], "\(name): expected")
            }
            for vector in file["rollover"] as? [[String: String]] ?? [] {
                let now = try XCTUnwrap(Self.minute(vector["now"]))
                XCTAssertEqual(Health.checkInDay(now).iso, vector["day"], "check_in_day of \(now)")
            }
            for vector in file["bedtime"] as? [[String: String]] ?? [] {
                let day = try XCTUnwrap(VaultDay(iso: vector["day"] ?? ""))
                let time = try XCTUnwrap(ClockTime(vector["bedtime"] ?? ""))
                XCTAssertEqual(Health.bedtimeOn(day, time: time).description, vector["due"], "bedtime_on(\(day.iso), \(time))")
            }
            for vector in file["sections"] as? [[String: Any]] ?? [] {
                let name = vector["name"] as? String ?? ""
                let note = try XCTUnwrap(vector["note"] as? String)
                XCTAssertEqual(Health.sectionVersions(note)?.count ?? 0, vector["versions"] as? Int, "\(name): versions")
                XCTAssertEqual(Health.parseSection(note), Self.entry(vector["entry"]), "\(name): entry")
            }
            for vector in file["build"] as? [[String: Any]] ?? [] {
                let name = vector["name"] as? String ?? ""
                let entry = try XCTUnwrap(Self.entry(vector["entry"]))
                let lines = Health.sectionLines(entry)
                XCTAssertEqual(lines, vector["lines"] as? [String], "\(name): lines")
                let note = vector["note"] as? String
                let seed = vector["seed"] as? String
                let operation = Health.sectionOperation(note: note, lines: lines)
                let placed = Health.placeSection(note: note, seed: seed, lines: lines)
                if vector["operation"] as? String == "refused" {
                    let line = try XCTUnwrap(vector["refused_line"] as? Int)
                    XCTAssertEqual(try? operation.get(), nil, "\(name): operation refused")
                    if case .failure(let error) = operation { XCTAssertEqual(error, .unreachable(line), "\(name): operation's line") }
                    if case .failure(let error) = placed { XCTAssertEqual(error, .unreachable(line), "\(name): placement's line") } else { XCTFail("\(name): placed") }
                    continue
                }
                XCTAssertEqual((try? operation.get())?.kind.rawValue, vector["operation"] as? String, "\(name): operation")
                XCTAssertEqual(try? placed.get(), vector["result"] as? String, "\(name): result")
            }
            for vector in file["log_lines"] as? [[String: Any]] ?? [] {
                let line = try XCTUnwrap(vector["line"] as? String)
                let parsed = Health.parseLogLine(line)
                guard let wanted = vector["parsed"] as? [String: Any] else {
                    XCTAssertNil(parsed, "\(line): not a record")
                    continue
                }
                let record = try XCTUnwrap(parsed, "\(line): a record")
                XCTAssertEqual(record.date.iso, wanted["date"] as? String, "\(line): date")
                XCTAssertEqual(record.marker, wanted["marker"] as? String, "\(line): marker")
                XCTAssertEqual(record.record, try Self.record(wanted), "\(line): record")
                XCTAssertEqual(Health.formatLogLine(record), vector["formatted"] as? String, "\(line): formatted")
                XCTAssertEqual(Health.parseLogLine(Health.formatLogLine(record)), record, "\(line): reads back")
            }
            for vector in file["energy_slots"] as? [[String: Any]] ?? [] {
                let name = vector["name"] as? String ?? ""
                let times = try (vector["times"] as? [String] ?? []).map { try XCTUnwrap(ClockTime($0), name) }
                let readings = try (vector["readings"] as? [String] ?? []).map { try XCTUnwrap(LocalMinute($0), name) }
                let now = try XCTUnwrap(Self.minute(vector["now"] as? String), name)
                XCTAssertEqual(Health.openEnergySlot(times: times, readings: readings, now: now)?.description, vector["open"] as? String, name)
            }
            if file["energy_slots"] != nil {
                XCTAssertFalse((file["energy_slots"] as? [Any] ?? []).isEmpty, "energy_slots has cases")
            }
        }
    }

    static func record(_ parsed: [String: Any]) throws -> HealthRecord {
        func number(_ object: [String: Any], _ key: String) -> UInt32? {
            (object[key] as? Int).flatMap(UInt32.init(exactly:))
        }
        if let sleep = parsed["sleep"] as? [String: Any] {
            return .sleep(Sleep(start: try XCTUnwrap(ClockTime(sleep["start"] as? String ?? "")), end: try XCTUnwrap(ClockTime(sleep["end"] as? String ?? "")),
                                asleep: try XCTUnwrap(number(sleep, "asleep")), deep: number(sleep, "deep"), rem: number(sleep, "rem"),
                                core: number(sleep, "core"), awake: number(sleep, "awake")))
        }
        if let workout = parsed["workout"] as? [String: Any] {
            return .workout(Workout(activity: workout["activity"] as? String ?? "", start: try XCTUnwrap(ClockTime(workout["start"] as? String ?? "")),
                                    minutes: try XCTUnwrap(number(workout, "minutes")), energyKcal: number(workout, "energy_kcal")))
        }
        if let energy = parsed["energy"] as? [String: Any] {
            return .energy(Energy(time: try XCTUnwrap(ClockTime(energy["time"] as? String ?? "")), level: try XCTUnwrap(energy["level"] as? Int)))
        }
        let vitals = try XCTUnwrap(parsed["vitals"] as? [String: Any])
        return .vitals(Vitals(restingHeartRate: number(vitals, "rhr"), heartRateVariability: number(vitals, "hrv"),
                              steps: number(vitals, "steps"), activeKcal: number(vitals, "active_kcal")))
    }
}
