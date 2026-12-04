// 日历和提醒事项的小帮手。由应用在第一次用到时编译成可执行文件，之后直接运行。
// 用 EventKit 而不是 AppleScript：重复的日程（每周例会之类）只有它能正确展开。
//
// 用法：
//   events <开始 yyyy-MM-dd> <结束 yyyy-MM-dd>
//   add-event <标题> <开始 yyyy-MM-dd HH:mm> <结束 yyyy-MM-dd HH:mm>
//   todos
//   add-todo <标题> [到期 yyyy-MM-dd HH:mm]
// 结果打印到标准输出；出错时第一行以 ERR 开头。

import EventKit
import Foundation

let store = EKEventStore()
let args = Array(CommandLine.arguments.dropFirst())

func fail(_ message: String) -> Never {
    print("ERR \(message)")
    exit(1)
}

func formatter(_ pattern: String) -> DateFormatter {
    let f = DateFormatter()
    f.locale = Locale(identifier: "en_US_POSIX")
    f.dateFormat = pattern
    return f
}
let day = formatter("yyyy-MM-dd")
let minute = formatter("yyyy-MM-dd HH:mm")

func parse(_ f: DateFormatter, _ text: String) -> Date {
    guard let d = f.date(from: text) else { fail("`\(text)` is not a valid date. Use the form \(f.dateFormat!).") }
    return d
}

/// 等用户在系统的授权框里点完。拒绝了就说清楚去哪里改
func access(_ what: EKEntityType) {
    let sem = DispatchSemaphore(value: 0)
    var granted = false
    let done: (Bool, Error?) -> Void = { ok, _ in granted = ok; sem.signal() }
    if what == .event { store.requestFullAccessToEvents(completion: done) } else { store.requestFullAccessToReminders(completion: done) }
    if sem.wait(timeout: .now() + 120) == .timedOut { fail("the user has not answered the permission prompt yet.") }
    if !granted {
        fail("no permission to access \(what == .event ? "Calendar" : "Reminders"). The user can allow it in System Settings > Privacy & Security.")
    }
}

guard let command = args.first else { fail("missing command.") }
switch command {
case "events":
    guard args.count == 3 else { fail("usage: events <from> <to>") }
    access(.event)
    let from = parse(day, args[1])
    let to = Calendar.current.date(byAdding: .day, value: 1, to: parse(day, args[2]))!
    let events = store.events(matching: store.predicateForEvents(withStart: from, end: to, calendars: nil)).sorted { $0.startDate < $1.startDate }
    if events.isEmpty { print("No events from \(args[1]) to \(args[2]).") }
    for e in events.prefix(80) {
        let when = e.isAllDay ? "\(day.string(from: e.startDate)) all day" : "\(minute.string(from: e.startDate)) ~ \(minute.string(from: e.endDate))"
        var line = "\(when) | \(e.title ?? "(no title)") | calendar: \(e.calendar.title)"
        if let place = e.location, !place.isEmpty { line += " | at: \(place)" }
        print(line)
    }
case "add-event":
    guard args.count == 4 else { fail("usage: add-event <title> <start> <end>") }
    access(.event)
    let e = EKEvent(eventStore: store)
    e.title = args[1]
    e.startDate = parse(minute, args[2])
    e.endDate = parse(minute, args[3])
    if e.endDate <= e.startDate { fail("the end must be after the start.") }
    guard let calendar = store.defaultCalendarForNewEvents else { fail("there is no default calendar to add events to.") }
    e.calendar = calendar
    do { try store.save(e, span: .thisEvent) } catch { fail("could not save the event: \(error.localizedDescription)") }
    print("Added to the calendar \"\(calendar.title)\": \(args[1]), \(args[2]) ~ \(args[3]).")
case "todos":
    access(.reminder)
    let sem = DispatchSemaphore(value: 0)
    var found: [EKReminder] = []
    store.fetchReminders(matching: store.predicateForIncompleteReminders(withDueDateStarting: nil, ending: nil, calendars: nil)) { found = $0 ?? []; sem.signal() }
    sem.wait()
    if found.isEmpty { print("No open reminders.") }
    for r in found.prefix(80) {
        var line = "\(r.title ?? "(no title)") | list: \(r.calendar.title)"
        if let due = r.dueDateComponents, let date = Calendar.current.date(from: due) { line += " | due: \(minute.string(from: date))" }
        print(line)
    }
case "add-todo":
    guard args.count == 2 || args.count == 3 else { fail("usage: add-todo <title> [due]") }
    access(.reminder)
    let r = EKReminder(eventStore: store)
    r.title = args[1]
    guard let list = store.defaultCalendarForNewReminders() else { fail("there is no default list to add reminders to.") }
    r.calendar = list
    if args.count == 3 {
        let due = parse(minute, args[2])
        r.dueDateComponents = Calendar.current.dateComponents([.year, .month, .day, .hour, .minute], from: due)
        r.addAlarm(EKAlarm(absoluteDate: due))
    }
    do { try store.save(r, commit: true) } catch { fail("could not save the reminder: \(error.localizedDescription)") }
    print("Added to the Reminders list \"\(list.title)\": \(args[1])\(args.count == 3 ? ", due \(args[2])" : "").")
default:
    fail("unknown command `\(command)`.")
}
