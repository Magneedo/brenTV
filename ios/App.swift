// The app on iOS: a view the core paints, and what the system tells it.

import IOSurface
import UIKit
import UniformTypeIdentifiers

@main
final class App: UIResponder, UIApplicationDelegate {
  func application(
    _ application: UIApplication, configurationForConnecting session: UISceneSession,
    options: UIScene.ConnectionOptions
  ) -> UISceneConfiguration {
    let configuration = UISceneConfiguration(name: nil, sessionRole: session.role)
    configuration.delegateClass = Scene.self
    return configuration
  }
}

final class Scene: UIResponder, UIWindowSceneDelegate {
  var window: UIWindow?

  func scene(
    _ scene: UIScene, willConnectTo session: UISceneSession,
    options: UIScene.ConnectionOptions
  ) {
    guard let scene = scene as? UIWindowScene else { return }
    let data = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
    br_start(NSHomeDirectory(), data.path)
    let window = UIWindow(windowScene: scene)
    window.rootViewController = Screen()
    window.makeKeyAndVisible()
    self.window = window
  }

  func sceneDidEnterBackground(_ scene: UIScene) {
    // Time to finish what is being written.
    let task = UIApplication.shared.beginBackgroundTask()
    br_active(false)
    Screen.main.canvas.isHere = false
    Screen.main.canvas.rest()
    Screen.main.canvas.look()
    UIApplication.shared.endBackgroundTask(task)
  }

  func sceneWillEnterForeground(_ scene: UIScene) {
    askForTime()
    br_active(true)
    Screen.main.canvas.isHere = true
    Screen.main.canvas.wake()
  }

  func sceneDidDisconnect(_ scene: UIScene) {
    (window?.rootViewController as? Screen)?.canvas.end()
  }
}

final class Screen: UIViewController, UIDocumentPickerDelegate {
  static private(set) var main: Screen!
  let canvas = Canvas()
  /// Something that was over the screen has gone.
  var onReturn: () -> Void = {}
  private var isSaving = false

  override func loadView() {
    Screen.main = self
    view = canvas
  }

  override var preferredStatusBarStyle: UIStatusBarStyle { .lightContent }

  override func viewDidAppear(_ animated: Bool) {
    super.viewDidAppear(animated)
    onReturn()
  }

  func pick() {
    show(UIDocumentPickerViewController(forOpeningContentTypes: [.item], asCopy: true))
  }

  func save(_ file: URL) {
    show(UIDocumentPickerViewController(forExporting: [file]), saving: true)
  }

  private func show(_ picker: UIDocumentPickerViewController, saving: Bool = false) {
    isSaving = saving
    picker.delegate = self
    present(picker, animated: true)
  }

  func documentPicker(_ picker: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
    if isSaving {
      br_saved(true)
    } else if let file = urls.first {
      br_picked(file.path)
    }
    canvas.wake()
  }

  func documentPickerWasCancelled(_ picker: UIDocumentPickerViewController) {
    if isSaving { br_saved(false) }
    canvas.wake()
  }
}

final class Canvas: UIView, UITextFieldDelegate, UIScrollViewDelegate {
  /// Pictures of the screen, and the number of the frame each holds.
  private var surfaces: [(picture: IOSurface, frame: Int)] = []
  private var count = 0
  private var link: CADisplayLink!
  private var timer: Timer?
  private var keyboard: CGFloat = 0
  /// Whether somebody can see it.
  var isHere = true
  private var field: (id: UInt64, view: UITextField)?
  private var spots: [Spot] = []

  init() {
    super.init(frame: .zero)
    backgroundColor = UIColor(white: 0x22 / 255, alpha: 1)
    isMultipleTouchEnabled = true
    layer.contentsGravity = .topLeft
    link = CADisplayLink(target: self, selector: #selector(look))
    link.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
    link.isPaused = true
    link.add(to: .main, forMode: .common)

    let edge = UIScreenEdgePanGestureRecognizer(target: self, action: #selector(goBack))
    edge.edges = .left
    addGestureRecognizer(edge)
    addGestureRecognizer(UIHoverGestureRecognizer(target: self, action: #selector(hover)))
    // Trackpads and mice only.
    let wheel = UIPanGestureRecognizer(target: self, action: #selector(scroll))
    wheel.allowedScrollTypesMask = .all
    let pinch = UIPinchGestureRecognizer(target: self, action: #selector(zoom))
    for gesture in [wheel, pinch] {
      gesture.allowedTouchTypes = []
      addGestureRecognizer(gesture)
    }

    // Only there to be told of a tap on the status bar.
    let top = UIScrollView()
    top.contentSize = CGSize(width: 1, height: 100)
    top.contentOffset.y = 50
    top.frame = CGRect(x: 0, y: 0, width: 1, height: 1)
    top.delegate = self
    addSubview(top)

    let news = NotificationCenter.default
    news.addObserver(
      self, selector: #selector(moveKeyboard),
      name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
    news.addObserver(
      self, selector: #selector(listen),
      name: UIAccessibility.voiceOverStatusDidChangeNotification, object: nil)
    news.addObserver(
      self, selector: #selector(resizeText),
      name: UIContentSizeCategory.didChangeNotification, object: nil)
    listen()
  }

  /// Its window is gone; another one may come.
  func end() {
    link.invalidate()
    timer?.invalidate()
  }

  func scrollViewShouldScrollToTop(_ view: UIScrollView) -> Bool {
    key(0xf729)
    return false
  }

  required init?(coder: NSCoder) { nil }

  // MARK: Painting

  private var scale: CGFloat { window?.screen.scale ?? 1 }

  override func didMoveToWindow() {
    super.didMoveToWindow()
    layer.contentsScale = scale
    becomeFirstResponder()
  }

  override func layoutSubviews() {
    super.layoutSubviews()
    resize()
    look()
  }

  override func safeAreaInsetsDidChange() {
    super.safeAreaInsetsDidChange()
    setNeedsLayout()
  }

  private func resize() {
    let i = safeAreaInsets
    let insets = [i.top, i.right, i.bottom, i.left].map(Float.init)
    let (width, height) = (bounds.width * scale, bounds.height * scale)
    let text = UIFontMetrics.default.scaledValue(for: 16) / 16
    br_resize(
      Int32(width.rounded()), Int32(height.rounded()), Float(scale), Float(text), insets,
      Float(keyboard))
  }

  @objc private func resizeText() {
    resize()
    wake()
  }

  /// Something may have changed: looks again at the next frame.
  func wake() {
    if isHere {
      link.isPaused = false
    } else {
      // No frames come in the background, where sound and the small picture
      // go on.
      DispatchQueue.main.async { [self] in look() }
    }
  }

  /// Gives back the memory only needed while things move.
  func rest() {
    surfaces.removeAll { $0.frame != count }
  }

  @objc func look() {
    timer?.invalidate()
    let due = br_next()
    if due >= 0, due < 0.004 { br_tick() }
    if br_settle(), isHere { paint() }
    if isHere { showField() }
    let next = br_next()
    link.isPaused = !isHere || next < 0 || next > 0.02
    guard link.isPaused else { return }
    let wait = next < 0 ? 2 : isHere ? next : max(next, 1)
    timer = Timer(timeInterval: wait, repeats: false) { [weak self] _ in
      next < 0 ? self?.rest() : self?.wake()
    }
    RunLoop.main.add(timer!, forMode: .common)
  }

  private func paint() {
    let (width, height) = (Int(bounds.width * scale), Int(bounds.height * scale))
    guard width > 0, height > 0 else { return }
    surfaces.removeAll { $0.picture.width != width || $0.picture.height != height }
    // One that is not on the screen, or a new one.
    let free = surfaces.firstIndex { $0.frame != count && !$0.picture.isInUse }
    let at = free ?? surfaces.count
    if free == nil {
      let bgra: UInt32 = 0x4247_5241
      guard
        let picture = IOSurface(properties: [
          .width: width, .height: height, .bytesPerElement: 4, .pixelFormat: bgra,
        ])
      else { return }
      surfaces.append((picture, 0))
    }
    let (picture, frame) = surfaces[at]
    picture.lock(options: [], seed: nil)
    let stride = picture.bytesPerRow / 4
    br_paint(
      picture.baseAddress.assumingMemoryBound(to: UInt32.self), stride, stride * height,
      frame == 0 ? 0 : count + 1 - frame)
    picture.unlock(options: [], seed: nil)
    count += 1
    surfaces[at].frame = count
    layer.contents = picture
    if UIAccessibility.isVoiceOverRunning { readAgain() }
  }

  // MARK: Fingers and pointers

  private func send(_ what: Int, _ finger: UInt64 = 0, _ at: CGPoint = .zero) {
    br_pointer(Int32(what), finger, Float(at.x), Float(at.y))
    wake()
  }

  private func each(_ touches: Set<UITouch>, _ what: Int) {
    for touch in touches {
      let finger = UInt64(UInt(bitPattern: Unmanaged.passUnretained(touch).toOpaque()))
      send(what, finger, touch.location(in: self))
    }
  }

  override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
    if event?.buttonMask.contains(.secondary) == true, let touch = touches.first {
      send(BR_MOVE, 0, touch.location(in: self))
      return send(BR_SECONDARY)
    }
    each(touches, BR_DOWN)
  }

  override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
    each(touches, BR_MOVE)
  }

  override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
    each(touches, BR_UP)
  }

  override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
    send(BR_CANCEL)
  }

  @objc private func goBack(_ gesture: UIScreenEdgePanGestureRecognizer) {
    guard gesture.state == .ended else { return }
    let far = gesture.translation(in: self).x > bounds.width / 3
    if far || gesture.velocity(in: self).x > 500 { key(0x1b) }
  }

  @objc private func hover(_ gesture: UIHoverGestureRecognizer) {
    let here = gesture.state == .began || gesture.state == .changed
    send(here ? BR_MOVE : BR_LEAVE, 0, gesture.location(in: self))
  }

  @objc private func scroll(_ gesture: UIPanGestureRecognizer) {
    if gesture.state == .began {
      send(BR_MOVE, 0, gesture.location(in: self))
    }
    send(BR_WHEEL, 0, gesture.translation(in: self))
    gesture.setTranslation(.zero, in: self)
    if gesture.state == .ended { send(BR_WHEEL_END) }
  }

  @objc private func zoom(_ gesture: UIPinchGestureRecognizer) {
    send(BR_ZOOM, 0, CGPoint(x: gesture.scale, y: 0))
    gesture.scale = 1
  }

  // MARK: Keys

  override var canBecomeFirstResponder: Bool { true }

  private func key(_ key: UInt32, _ text: String = "", _ flags: UIKeyModifierFlags = []) {
    br_key(
      key, text, flags.contains(.shift), flags.contains(.control), flags.contains(.alternate),
      flags.contains(.command))
    wake()
  }

  override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
    var others = presses
    for press in presses {
      guard let pressed = press.key else { continue }
      let named: UInt32? =
        switch pressed.keyCode {
        case .keyboardEscape: 0x1b
        case .keyboardReturnOrEnter, .keypadEnter: 0x0d
        case .keyboardTab: 0x09
        case .keyboardDeleteOrBackspace: 0x08
        case .keyboardDeleteForward: 0x7f
        case .keyboardUpArrow: 0xf700
        case .keyboardDownArrow: 0xf701
        case .keyboardLeftArrow: 0xf702
        case .keyboardRightArrow: 0xf703
        case .keyboardHome: 0xf729
        case .keyboardEnd: 0xf72b
        case .keyboardPageUp: 0xf72c
        case .keyboardPageDown: 0xf72d
        default: nil
        }
      // A text field gets the others itself.
      if field != nil, named != 0x1b, named != 0x09 { continue }
      let character = pressed.modifierFlags.intersection([.control, .command]).isEmpty
        ? pressed.characters : pressed.charactersIgnoringModifiers
      guard let code = named ?? character.unicodeScalars.first?.value else { continue }
      others.remove(press)
      key(code, named == nil ? character : "", pressed.modifierFlags)
    }
    if !others.isEmpty { super.pressesBegan(others, with: event) }
  }

  @objc private func moveKeyboard(_ news: Notification) {
    let end = news.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect ?? .zero
    let covered = bounds.intersection(convert(end, from: nil))
    // A small floating keyboard covers no edge.
    keyboard = covered.maxY >= bounds.maxY && covered.width >= bounds.width ? covered.height : 0
    resize()
    wake()
  }

  // MARK: Text fields

  /// Puts the system's own text field where the core wants one.
  private func showField() {
    guard let wanted = br_field_shown()?.pointee else {
      if let old = field?.view {
        field = nil
        old.removeFromSuperview()
        becomeFirstResponder()
      }
      return
    }
    // The core's go as soon as it is asked again, which the keyboard does.
    let text = String(cString: wanted.text)
    if field?.id != wanted.id {
      field?.view.removeFromSuperview()
      let view = line(wanted)
      field = (wanted.id, view)
      addSubview(view)
      view.text = text
      view.becomeFirstResponder()
      spots = []
      if UIAccessibility.isVoiceOverRunning { readAgain() }
    }
    guard let view = field?.view else { return }
    view.frame = CGRect(
      x: CGFloat(wanted.x), y: CGFloat(wanted.y), width: CGFloat(wanted.width),
      height: CGFloat(wanted.height))
    view.font = .systemFont(ofSize: CGFloat(wanted.size))
    if view.isSecureTextEntry != wanted.secret {
      view.isSecureTextEntry = wanted.secret
      // The first key would remove it otherwise.
      view.text = ""
      view.insertText(text)
    }
    if view.markedTextRange == nil, text != view.text { view.text = text }
  }

  private func line(_ wanted: br_field) -> UITextField {
    let view = UITextField()
    view.delegate = self
    view.textColor = Canvas.ink
    view.attributedPlaceholder = NSAttributedString(
      string: String(cString: wanted.hint),
      attributes: [.foregroundColor: UIColor(white: 0x88 / 255, alpha: 1)])
    view.isSecureTextEntry = wanted.secret
    view.keyboardType = [.default, .URL, .numbersAndPunctuation][Int(wanted.keys)]
    view.keyboardAppearance = .dark
    view.autocapitalizationType = .none
    view.autocorrectionType = .no
    view.returnKeyType = .done
    view.addTarget(self, action: #selector(changed), for: .editingChanged)
    return view
  }

  private static let ink = UIColor(white: 0xee / 255, alpha: 1)

  @objc private func changed() {
    br_text(field?.view.text ?? "")
    wake()
  }

  func textFieldShouldReturn(_ view: UITextField) -> Bool {
    br_text(nil)
    wake()
    return false
  }

  // MARK: VoiceOver

  final class Spot: UIAccessibilityElement {
    var id: UInt64 = 0

    override func accessibilityActivate() -> Bool {
      guard id != 0 else { return false }
      br_activate(id)
      Screen.main.canvas.wake()
      return true
    }
  }

  @objc private func listen() {
    br_listen(UIAccessibility.isVoiceOverRunning)
    if link != nil { wake() }
  }

  /// Has VoiceOver look again when other things are on the screen.
  private func readAgain() {
    var found: [Spot] = []
    withUnsafeMutablePointer(to: &found) {
      br_elements($0) { to, id, x, y, width, height, text in
        let canvas = Screen.main.canvas
        let spot = Spot(accessibilityContainer: canvas)
        spot.id = id
        spot.accessibilityLabel = String(cString: text!)
        spot.accessibilityTraits = id == 0 ? .staticText : .button
        spot.accessibilityFrameInContainerSpace = CGRect(
          x: CGFloat(x), y: CGFloat(y), width: CGFloat(width), height: CGFloat(height))
        to!.assumingMemoryBound(to: [Spot].self).pointee.append(spot)
      }
    }
    let same = found.elementsEqual(spots) {
      $0.accessibilityLabel == $1.accessibilityLabel
        && $0.accessibilityFrameInContainerSpace == $1.accessibilityFrameInContainerSpace
    }
    if same { return }
    if !spots.isEmpty, found.elementsEqual(spots, by: { $0.id == $1.id }) {
      // The same things say something else, or moved: whoever is on one stays.
      for (new, old) in zip(found, spots) {
        old.accessibilityLabel = new.accessibilityLabel
        old.accessibilityFrameInContainerSpace = new.accessibilityFrameInContainerSpace
      }
      return
    }
    spots = found
    accessibilityElements = spots + [field?.view].compactMap { $0 }
    UIAccessibility.post(notification: .layoutChanged, argument: nil)
  }

  override func accessibilityScroll(_ direction: UIAccessibilityScrollDirection) -> Bool {
    let page = bounds.height * 0.8
    let by: CGPoint
    switch direction {
    case .up, .previous: by = CGPoint(x: 0, y: page)
    case .down, .next: by = CGPoint(x: 0, y: -page)
    case .left:
      key(0xf703)
      return true
    default:
      key(0xf702)
      return true
    }
    send(BR_MOVE, 0, CGPoint(x: bounds.midX, y: bounds.midY))
    send(BR_WHEEL, 0, by)
    return true
  }

  override func accessibilityPerformEscape() -> Bool {
    key(0x1b)
    return true
  }
}
