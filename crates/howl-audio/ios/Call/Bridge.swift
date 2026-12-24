// The app's side of the call's Live Activity: src/ios_notice.rs shows,
// updates and ends it through these C functions, and hears through them
// the presses that the widget extension relays.

import ActivityKit
import Foundation
import UIKit

private enum Command {
    case show(HowlCallAttributes.ContentState)
    case end
    /// The app came to the front, where alone an activity can start.
    case front
    /// The app is about to quit: end every activity, signal, and take no
    /// more commands.
    case quit(DispatchSemaphore)
}

/// One consumer, so the commands reach ActivityKit in the order Rust sent
/// them, though update and end are async.
private let commands: AsyncStream<Command>.Continuation = {
    let (stream, continuation) = AsyncStream<Command>.makeStream()
    NotificationCenter.default.addObserver(
        forName: UIApplication.didBecomeActiveNotification, object: nil, queue: nil
    ) { _ in continuation.yield(.front) }
    // A call keeps the app running in the background, so a swipe in the
    // app switcher reaches here; without it the activity would outlive
    // the call until the next launch. iOS kills the app about five
    // seconds after this notification, so the wait stops sooner.
    NotificationCenter.default.addObserver(
        forName: UIApplication.willTerminateNotification, object: nil, queue: nil
    ) { _ in
        let done = DispatchSemaphore(value: 0)
        continuation.yield(.quit(done))
        _ = done.wait(timeout: .now() + 3)
    }
    Task.detached { await run(stream) }
    return continuation
}()

private func run(_ stream: AsyncStream<Command>) async {
    // An activity outlives a process that ended before `.quit` ran: a
    // crash, or a kill by the system.
    for old in Activity<HowlCallAttributes>.activities {
        await old.end(nil, dismissalPolicy: .immediate)
    }
    var current: Activity<HowlCallAttributes>?
    // The call's content, for an activity that could not start yet.
    var wanted: HowlCallAttributes.ContentState?
    for await command in stream {
        switch command {
        case .show(let state):
            wanted = state
            if let activity = current, !gone(activity) {
                await activity.update(ActivityContent(state: state, staleDate: nil))
            } else {
                await remove(current)
                current = start(state)
            }
        case .front:
            if let state = wanted, current.map(gone) ?? true {
                await remove(current)
                current = start(state)
            }
        case .end:
            wanted = nil
            await remove(current)
            current = nil
        case .quit(let done):
            for activity in Activity<HowlCallAttributes>.activities {
                await activity.end(nil, dismissalPolicy: .immediate)
            }
            done.signal()
            return
        }
    }
}

/// An activity the system ended, at its time limit, or the user
/// dismissed. Only `.show` or `.front` requests a new one in its place,
/// while the call goes on.
private func gone(_ activity: Activity<HowlCallAttributes>) -> Bool {
    activity.activityState == .ended || activity.activityState == .dismissed
}

/// Also one that is `gone`: iOS leaves an activity it ended at its time
/// limit on the lock screen for up to four more hours, beside a new one.
/// Unverified: `end` removes that one too.
private func remove(_ activity: Activity<HowlCallAttributes>?) async {
    await activity?.end(nil, dismissalPolicy: .immediate)
}

/// `nil` while Live Activities are off or the app is in the background.
private func start(_ state: HowlCallAttributes.ContentState) -> Activity<HowlCallAttributes>? {
    guard ActivityAuthorizationInfo().areActivitiesEnabled else { return nil }
    return try? Activity.request(
        attributes: HowlCallAttributes(), content: ActivityContent(state: state, staleDate: nil),
        pushType: nil)
}

/// Every process on the device shares Darwin notifications, so the names
/// carry the app's bundle id: another build of Howl hears its own keys.
private let scope = "\(Bundle.main.bundleIdentifier ?? "")."

private var relay: (@convention(c) (UnsafePointer<CChar>) -> Void)?

/// Hands `on` the name, unscoped, each time a key posts it.
@_cdecl("howl_activity_listen")
public func howlActivityListen(
    _ name: UnsafePointer<CChar>, _ on: @convention(c) (UnsafePointer<CChar>) -> Void
) {
    relay = on
    CFNotificationCenterAddObserver(
        CFNotificationCenterGetDarwinNotifyCenter(), nil,
        { _, _, posted, _, _ in
            guard let posted = posted?.rawValue as String?, let relay else { return }
            relay(String(posted.dropFirst(scope.count)))
        }, (scope + String(cString: name)) as CFString, nil, .deliverImmediately)
}

/// A key shows when both its label and its name are there; a negative
/// `sinceMs` shows no timer.
@_cdecl("howl_activity_show")
public func howlActivityShow(
    _ title: UnsafePointer<CChar>, _ channel: UnsafePointer<CChar>,
    _ server: UnsafePointer<CChar>, _ sinceMs: Int64, _ muted: Bool,
    _ micLabel: UnsafePointer<CChar>?, _ micPress: UnsafePointer<CChar>?,
    _ leaveLabel: UnsafePointer<CChar>?, _ leavePress: UnsafePointer<CChar>?
) {
    func key(_ label: UnsafePointer<CChar>?, _ press: UnsafePointer<CChar>?) -> HowlCallAttributes.Key? {
        guard let label, let press else { return nil }
        return .init(label: String(cString: label), press: scope + String(cString: press))
    }
    let state = HowlCallAttributes.ContentState(
        title: String(cString: title),
        channel: String(cString: channel),
        server: String(cString: server),
        since: sinceMs < 0 ? nil : Date(timeIntervalSince1970: Double(sinceMs) / 1000),
        mic: key(micLabel, micPress).map { .init(muted: muted, key: $0) },
        leave: key(leaveLabel, leavePress))
    commands.yield(.show(state))
}

@_cdecl("howl_activity_end")
public func howlActivityEnd() {
    commands.yield(.end)
}
