// Apple's player, over everything else; see brentv.h.

import AVKit
import MediaPlayer

@_cdecl("ios_play")
func play(_ video: UnsafePointer<br_video>) -> Bool {
  let v = video.pointee
  let (address, agent) = (String(cString: v.url), String(cString: v.agent))
  var options: [String: Any] = [:]
  if !agent.isEmpty {
    guard #available(iOS 16, *) else { return false }
    options[AVURLAssetHTTPUserAgentKey] = agent
  }
  let url = address.hasPrefix("/") ? URL(fileURLWithPath: address) : URL(string: address)
  let video = Player.Video(
    asset: url.map { AVURLAsset(url: $0, options: options) }, title: String(cString: v.title),
    start: v.start, whole: v.whole, live: v.live, background: v.background, corner: v.corner,
    quiet: v.quiet)
  DispatchQueue.main.async { Player.shared.open(video) }
  return true
}

@_cdecl("ios_stop")
func stop() {
  DispatchQueue.main.async { Player.shared.close() }
}

@_cdecl("ios_title")
func title(_ title: UnsafePointer<CChar>) {
  Player.shared.rename(String(cString: title))
}

final class Player: NSObject, AVPlayerViewControllerDelegate {
  struct Video {
    let asset: AVURLAsset?
    let title: String
    let start: Double
    let whole, live, background, corner, quiet: Bool
  }

  static let shared = Player()
  /// A new one for each video, which goes away together with its screen: if
  /// they part while a subtitle shows, Apple's code draws it forever.
  private var player = AVPlayer()
  private var clock: Any?
  private var video: Video?
  /// What shows it. Without one, nothing is open.
  private var screen: AVPlayerViewController?
  private var watched: [NSKeyValueObservation] = []
  /// There was something to see or hear.
  private var begun = false
  /// It is where it should start, and not at the end.
  private var isPlaced = false
  private var isCorner = false
  /// The person wants it to go on, whatever the system does in between.
  private var wanted = false
  private var interrupted = false
  private var patience: DispatchWorkItem?
  private var info: [String: Any] = [:]
  private var remote: [MPRemoteCommand] = []

  override private init() {
    super.init()
    try? AVAudioSession.sharedInstance().setCategory(.playback, mode: .moviePlayback)
    on(UIApplication.didEnterBackgroundNotification) { [unowned self] _ in
      // The small picture needs a moment to come up.
      DispatchQueue.main.asyncAfter(deadline: .now() + 1) { self.goOnUnseen() }
    }
    on(UIApplication.willEnterForegroundNotification) { [unowned self] _ in
      guard let screen else { return }
      screen.player = player
      if isPlaced, !isCorner, !player.isExternalPlaybackActive {
        // The picture can stay black otherwise.
        player.seek(to: player.currentTime(), toleranceBefore: .zero, toleranceAfter: .zero)
      }
      if !begun, player.currentItem?.status != .failed { wait() }
    }
    on(AVAudioSession.interruptionNotification) { [unowned self] in interruption($0) }
    on(AVAudioSession.routeChangeNotification) { [unowned self] news in
      // Headphones were taken off.
      let why = news.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
      let gone = AVAudioSession.RouteChangeReason.oldDeviceUnavailable
      if why == gone.rawValue { pause() }
    }
    on(.AVPlayerItemDidPlayToEndTime) { [unowned self] news in
      guard news.object as? AVPlayerItem === player.currentItem, screen != nil else { return }
      isPlaced = false
      br_ended()
      Screen.main.canvas.wake()
    }
    on(.AVPlayerItemFailedToPlayToEndTime) { [unowned self] news in
      if news.object as? AVPlayerItem === player.currentItem { fail() }
    }
    listenToRemote()
  }

  private func on(_ name: Notification.Name, _ act: @escaping (Notification) -> Void) {
    NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main, using: act)
  }

  // MARK: Opening and closing

  func open(_ video: Video) {
    guard screen == nil, let asset = video.asset, Screen.main.presentedViewController == nil else {
      return closed(failed: true)
    }
    self.video = video
    (begun, isPlaced, wanted, interrupted) = (false, false, true, false)
    let item = AVPlayerItem(asset: asset)
    let screen = AVPlayerViewController()
    self.screen = screen
    // Live starts where the player puts it.
    var seek = video.start > 0 || video.whole
    isPlaced = !seek
    Screen.main.onReturn = { [unowned self] in check() }
    watched = [
      item.observe(\.status) { [weak self] item, _ in
        DispatchQueue.main.async {
          guard let self, item === self.player.currentItem else { return }
          if item.status == .failed { self.fail() }
          guard item.status == .readyToPlay, seek else { return }
          // A growing playlist ignores this any earlier.
          seek = false
          self.player.seek(to: CMTime(seconds: video.start, preferredTimescale: 600)) { _ in
            DispatchQueue.main.async { self.isPlaced = true }
          }
        }
      },
      screen.observe(\.isReadyForDisplay, options: .initial) { [weak self] screen, _ in
        DispatchQueue.main.async {
          guard let self, screen === self.screen, screen.isReadyForDisplay else { return }
          self.begin()
        }
      },
      player.observe(\.timeControlStatus) { [weak self] _, _ in
        DispatchQueue.main.async { self?.notice() }
      },
    ]
    clock = player.addPeriodicTimeObserver(
      forInterval: CMTime(value: 1, timescale: 2), queue: .main
    ) { [unowned self] _ in tick() }
    player.audiovisualBackgroundPlaybackPolicy = video.background ? .continuesIfPossible : .pauses
    player.replaceCurrentItem(with: item)
    screen.player = player
    screen.delegate = self
    screen.modalPresentationStyle = .fullScreen
    screen.updatesNowPlayingInfoCenter = false
    screen.allowsPictureInPicturePlayback = video.corner
    screen.canStartPictureInPictureAutomaticallyFromInline = video.corner
    announce(video)
    wait()
    Screen.main.present(screen, animated: true) { [self] in
      if screen === self.screen, item.status != .failed { resume() }
    }
  }

  /// Gives it time to show something.
  private func wait() {
    patience?.cancel()
    let patience = DispatchWorkItem { [weak self] in
      if self?.begun == false { self?.fail() }
    }
    self.patience = patience
    DispatchQueue.main.asyncAfter(deadline: .now() + 20, execute: patience)
  }

  private func begin() {
    begun = true
    patience?.cancel()
  }

  func close(failed: Bool = false) {
    guard let screen else { return }
    tick()
    self.screen = nil
    // The small picture may hold on to its screen.
    if isCorner { screen.player = nil }
    (wanted, interrupted, isCorner) = (false, false, false)
    patience?.cancel()
    watched = []
    player.pause()
    if let clock { player.removeTimeObserver(clock) }
    player = AVPlayer()
    remote.forEach { $0.isEnabled = false }
    info = [:]
    MPNowPlayingInfoCenter.default().nowPlayingInfo = nil
    release()
    guard let parent = screen.presentingViewController else { return closed(failed: failed) }
    parent.dismiss(animated: true) { [self] in closed(failed: failed) }
  }

  private func closed(failed: Bool) {
    br_closed(failed)
    Screen.main.canvas.becomeFirstResponder()
    Screen.main.canvas.wake()
  }

  /// The person closed it in a way the player didn't tell of.
  func check() {
    if let screen, !isCorner, screen.presentingViewController == nil, !screen.isBeingPresented {
      close()
    }
  }

  /// The reason isn't told: it can contain addresses with passwords.
  private func fail() {
    guard let screen, let video else { return }
    (wanted, interrupted) = (false, false)
    patience?.cancel()
    player.pause()
    release()
    let act = { [self] in
      guard screen === self.screen, screen.presentedViewController == nil else { return }
      if video.quiet && !begun { return close(failed: true) }
      let text = video.live
        ? "Apple’s player could not play this channel. It may be offline, or in a format it does not know."
        : "Apple’s player could not play this format. Open an existing file in Media to prepare MP4, or use Download for a new copy."
      let alert = UIAlertController(title: "Cannot Play Video", message: text, preferredStyle: .alert)
      alert.addAction(UIAlertAction(title: "Close", style: .default) { [self] _ in close() })
      screen.present(alert, animated: true)
    }
    if let moving = screen.transitionCoordinator {
      moving.animate(alongsideTransition: nil) { _ in act() }
    } else {
      act()
    }
  }

  // MARK: Playing

  /// False if the system doesn't want sound now, as in a call.
  private func start() -> Bool {
    guard (try? AVAudioSession.sharedInstance().setActive(true)) != nil else { return false }
    wanted = true
    player.play()
    return true
  }

  private func resume() {
    if !start() { fail() }
  }

  @discardableResult private func pause() -> Bool {
    (wanted, interrupted) = (false, false)
    player.pause()
    return true
  }

  private func release() {
    try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
  }

  private func seek(_ seconds: Double) -> Bool {
    player.seek(to: CMTime(seconds: max(0, seconds), preferredTimescale: 600))
    return true
  }

  private var position: Double {
    let seconds = player.currentTime().seconds
    return seconds.isFinite ? max(0, seconds) : 0
  }

  /// The player's own buttons were used.
  private func notice() {
    guard screen != nil else { return }
    if player.timeControlStatus == .playing {
      // Maybe once more, from the end.
      if begun { isPlaced = true }
      wanted = true
    }
    if player.timeControlStatus == .paused, !interrupted,
      UIApplication.shared.applicationState == .active
    {
      wanted = false
    }
    tick()
  }

  private func tick() {
    guard let item = player.currentItem, screen != nil else { return }
    if !begun, position > 0, player.timeControlStatus == .playing {
      // What has only sound never shows a picture.
      let kinds = item.tracks.compactMap { $0.assetTrack?.mediaType }
      if kinds.contains(.audio), !kinds.contains(.video) { begin() }
    }
    if isPlaced { br_played(position) }
    let whole = item.duration.seconds
    info[MPNowPlayingInfoPropertyElapsedPlaybackTime] = position
    info[MPMediaItemPropertyPlaybackDuration] = whole.isFinite ? whole : 0
    info[MPNowPlayingInfoPropertyPlaybackRate] = player.rate
    MPNowPlayingInfoCenter.default().nowPlayingInfo = info
  }

  private func interruption(_ news: Notification) {
    guard screen != nil,
      let kind = news.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
    else { return }
    if kind == AVAudioSession.InterruptionType.began.rawValue {
      interrupted = wanted
      player.pause()
      return
    }
    let raw = news.userInfo?[AVAudioSessionInterruptionOptionKey] as? UInt ?? 0
    let more = AVAudioSession.InterruptionOptions(rawValue: raw).contains(.shouldResume)
    if interrupted, wanted, more { resume() }
    interrupted = false
  }

  /// Without the picture, the sound may go on in the background.
  private func goOnUnseen() {
    guard UIApplication.shared.applicationState == .background, !isCorner, let screen, let video
    else { return }
    guard video.background else { return player.pause() }
    screen.player = nil
    patience?.cancel()
    if wanted, !interrupted { resume() }
  }

  // MARK: The lock screen and headphones

  func rename(_ title: String) {
    guard screen != nil else { return }
    info[MPMediaItemPropertyTitle] = title
    MPNowPlayingInfoCenter.default().nowPlayingInfo = info
  }

  private func announce(_ video: Video) {
    info = [
      MPMediaItemPropertyTitle: video.title, MPNowPlayingInfoPropertyIsLiveStream: video.live,
    ]
    MPNowPlayingInfoCenter.default().nowPlayingInfo = info
    for (at, command) in remote.enumerated() { command.isEnabled = at < 3 || !video.live }
  }

  private func listenToRemote() {
    let center = MPRemoteCommandCenter.shared()
    center.nextTrackCommand.isEnabled = false
    center.previousTrackCommand.isEnabled = false
    center.skipForwardCommand.preferredIntervals = [15]
    center.skipBackwardCommand.preferredIntervals = [15]
    let add = { [self] (command: MPRemoteCommand, act: @escaping (MPRemoteCommandEvent) -> Bool) in
      command.isEnabled = false
      command.addTarget { [self] event in
        let work = { [self] () -> MPRemoteCommandHandlerStatus in
          guard screen != nil else { return .noSuchContent }
          let done = act(event)
          tick()
          return done ? .success : .commandFailed
        }
        return Thread.isMainThread ? work() : DispatchQueue.main.sync(execute: work)
      }
      remote.append(command)
    }
    let skip = { (event: MPRemoteCommandEvent) in
      (event as? MPSkipIntervalCommandEvent)?.interval ?? 15
    }
    add(center.playCommand) { [self] _ in start() }
    add(center.pauseCommand) { [self] _ in pause() }
    add(center.togglePlayPauseCommand) { [self] _ in
      player.timeControlStatus == .paused ? start() : pause()
    }
    // Only for what has a beginning.
    add(center.skipForwardCommand) { [self] in seek(position + skip($0)) }
    add(center.skipBackwardCommand) { [self] in seek(position - skip($0)) }
    add(center.changePlaybackPositionCommand) { [self] in
      guard let event = $0 as? MPChangePlaybackPositionCommandEvent else { return false }
      return seek(event.positionTime)
    }
  }

  // MARK: What the player tells

  func playerViewController(
    _ screen: AVPlayerViewController,
    willEndFullScreenPresentationWithAnimationCoordinator moving:
      UIViewControllerTransitionCoordinator
  ) {
    moving.animate(alongsideTransition: nil) { [self] moved in
      if !moved.isCancelled, !isCorner, screen === self.screen { close() }
    }
  }

  func playerViewControllerWillStartPictureInPicture(_ screen: AVPlayerViewController) {
    isCorner = true
  }

  func playerViewControllerDidStopPictureInPicture(_ screen: AVPlayerViewController) {
    guard screen === self.screen else { return }
    isCorner = false
    screen.presentingViewController == nil ? close() : goOnUnseen()
  }

  func playerViewController(
    _ screen: AVPlayerViewController, failedToStartPictureInPictureWithError error: Error
  ) {
    isCorner = false
    goOnUnseen()
  }

  func playerViewController(
    _ screen: AVPlayerViewController,
    restoreUserInterfaceForPictureInPictureStopWithCompletionHandler done:
      @escaping (Bool) -> Void
  ) {
    guard screen === self.screen else { return done(false) }
    screen.player = player
    if screen.presentingViewController != nil { return done(true) }
    guard Screen.main.presentedViewController == nil else { return done(false) }
    Screen.main.present(screen, animated: true) { done(true) }
  }
}
