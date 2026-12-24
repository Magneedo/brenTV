// What the core has the system do; see brentv.h.

import CoreText
import UIKit

@_cdecl("ios_wake")
func wake() {
  DispatchQueue.main.async {
    br_news()
    Screen.main?.canvas.wake()
  }
}

@_cdecl("ios_copy")
func copy(_ text: UnsafePointer<CChar>) {
  UIPasteboard.general.string = String(cString: text)
}

@_cdecl("ios_paste")
func paste() -> UnsafeMutablePointer<CChar>? {
  UIPasteboard.general.string.flatMap { strdup($0) }
}

@_cdecl("ios_open")
func open(_ url: UnsafePointer<CChar>) {
  if let url = URL(string: String(cString: url)) { UIApplication.shared.open(url) }
}

@_cdecl("ios_pick")
func pick() {
  DispatchQueue.main.async { Screen.main.pick() }
}

@_cdecl("ios_save")
func save(_ path: UnsafePointer<CChar>) {
  let file = URL(fileURLWithPath: String(cString: path))
  DispatchQueue.main.async { Screen.main.save(file) }
}

/// What still wants to go on in the background, and the system's leave.
private var awake = (0, UIBackgroundTaskIdentifier.invalid)

@_cdecl("ios_stay_awake")
func stayAwake(_ on: Bool) {
  awake.0 += on ? 1 : -1
  if awake.0 == 0 { rest() } else { askForTime() }
}

/// Also when the app comes back, for what the last time was not enough for.
func askForTime() {
  guard awake.0 > 0, awake.1 == .invalid else { return }
  awake.1 = UIApplication.shared.beginBackgroundTask {
    br_expired()
    rest()
  }
}

private func rest() {
  guard awake.1 != .invalid else { return }
  UIApplication.shared.endBackgroundTask(awake.1)
  awake.1 = .invalid
}

// MARK: Fonts

private func attribute<T>(_ font: CTFont, _ name: CFString) -> T? {
  CTFontCopyAttribute(font, name) as? T
}

@_cdecl("ios_font")
func findFont(
  _ family: UnsafePointer<CChar>, _ bold: Bool, _ italic: Bool, _ with: UInt32,
  _ file: UnsafeMutablePointer<CChar>, _ name: UnsafeMutablePointer<CChar>, _ room: Int
) -> Bool {
  var traits: UIFontDescriptor.SymbolicTraits = []
  if bold { traits.insert(.traitBold) }
  if italic { traits.insert(.traitItalic) }
  let named = { (family: String) in
    let plain = UIFontDescriptor(fontAttributes: [.family: family])
    return UIFont(descriptor: plain.withSymbolicTraits(traits) ?? plain, size: 16) as CTFont
  }
  var font: CTFont
  switch String(cString: family) {
  case "sans-serif":
    font = UIFont.systemFont(ofSize: 16, weight: bold ? .bold : .regular) as CTFont
    let url: URL? = attribute(font, kCTFontURLAttribute)
    if italic || !FileManager.default.isReadableFile(atPath: url?.path ?? "") {
      font = named("Helvetica Neue")
    }
  case "serif": font = named("Georgia")
  case "monospace": font = named("Menlo")
  case "emoji": font = named("Apple Color Emoji")
  case let family: font = named(family)
  }
  if let character = Unicode.Scalar(with), with != 0 {
    let text = String(Character(character)) as NSString
    font = CTFontCreateForString(font, text, CFRange(location: 0, length: text.length))
  }
  guard let url: URL = attribute(font, kCTFontURLAttribute) else { return false }
  let found = CTFontCopyPostScriptName(font) as String
  return strlcpy(file, url.path, room) < room && strlcpy(name, found, room) < room
}

/// Fonts in the sizes used, for as long as there is room for them.
private let fonts = NSCache<NSString, CTFont>()

private func font(_ glyph: br_glyph) -> CTFont? {
  let name = String(cString: glyph.name)
  let file = String(cString: glyph.file)
  // Books bring fonts of the same name with other letters in them.
  let own = file.isEmpty ? glyph.key : 0
  let key = "\(name) \(own) \(glyph.weight) \(glyph.optical) \(glyph.size)" as NSString
  if let font = fonts.object(forKey: key) { return font }
  var plain: CTFontDescriptor?
  if file.isEmpty {
    let data = Data(bytes: glyph.data, count: glyph.length) as CFData
    plain = CTFontManagerCreateFontDescriptorFromData(data)
  } else {
    let url = URL(fileURLWithPath: file) as CFURL
    let all = CTFontManagerCreateFontDescriptorsFromURL(url) as? [CTFontDescriptor] ?? []
    let named = all.first {
      CTFontDescriptorCopyAttribute($0, kCTFontNameAttribute) as? String == name
    }
    plain = named ?? all.first
  }
  guard var descriptor = plain else { return nil }
  if glyph.weight > 0 {
    let (weight, optical) = (0x7767_6874, 0x6f70_737a)  // wght, opsz
    let settings = [weight: glyph.weight, optical: glyph.optical]
    descriptor = CTFontDescriptorCreateCopyWithAttributes(
      descriptor, [kCTFontVariationAttribute: settings] as CFDictionary)
  }
  let font = CTFontCreateWithFontDescriptor(descriptor, CGFloat(glyph.size), nil)
  fonts.setObject(font, forKey: key)
  return font
}

@_cdecl("ios_glyph")
func drawGlyph(_ glyph: UnsafePointer<br_glyph>, _ mask: UnsafeMutablePointer<br_mask>)
  -> UnsafeMutablePointer<UInt8>?
{
  let glyph = glyph.pointee
  guard let font = font(glyph) else { return nil }
  var id = glyph.id
  var box = CTFontGetBoundingRectsForGlyphs(font, .horizontal, &id, nil, 1)
  if box.isEmpty { return nil }
  let slant = CGAffineTransform(a: 1, b: 0, c: glyph.slant ? 0.25 : 0, d: 1, tx: 0, ty: 0)
  let bolder = glyph.embolden ? CGFloat(glyph.size) / 40 : 0
  box = box.applying(slant).offsetBy(dx: CGFloat(glyph.shift), dy: 0)
  box = box.insetBy(dx: -bolder - 1, dy: -bolder - 1).integral
  let (width, height) = (Int(box.width), Int(box.height))
  guard width < 4096, height < 4096 else { return nil }
  let colored = CTFontGetSymbolicTraits(font).contains(.traitColorGlyphs)
  let row = colored ? width * 4 : width
  guard let bytes = calloc(row, height)?.assumingMemoryBound(to: UInt8.self) else { return nil }
  guard
    let context = CGContext(
      data: bytes, width: width, height: height, bitsPerComponent: 8, bytesPerRow: row,
      space: colored ? CGColorSpace(name: CGColorSpace.sRGB)! : CGColorSpaceCreateDeviceGray(),
      bitmapInfo: colored
        ? CGImageAlphaInfo.premultipliedLast.rawValue : CGImageAlphaInfo.none.rawValue)
  else {
    free(bytes)
    return nil
  }
  context.setAllowsFontSubpixelPositioning(true)
  context.setShouldSubpixelPositionFonts(true)
  context.setAllowsFontSubpixelQuantization(false)
  context.setShouldSubpixelQuantizeFonts(false)
  context.setFillColor(gray: 1, alpha: 1)
  if bolder > 0 {
    context.setStrokeColor(gray: 1, alpha: 1)
    context.setLineWidth(bolder)
    context.setTextDrawingMode(.fillStroke)
  }
  context.textMatrix = slant
  var place = CGPoint(x: CGFloat(glyph.shift) - box.minX, y: -box.minY)
  CTFontDrawGlyphs(font, &id, &place, 1, context)
  mask.pointee = br_mask(
    width: Int32(width), height: Int32(height), left: Int32(box.minX), top: Int32(box.maxY),
    colored: colored)
  return bytes
}

