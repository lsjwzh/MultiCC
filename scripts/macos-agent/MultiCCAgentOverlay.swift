import Foundation
import AppKit
import CoreGraphics

// Non-activating click-through intent overlay (Skydive-style).
// Renders a glowing highlight rectangle or crosshair pulse ring plus an optional
// floating pill label on a borderless NSWindow that never steals focus or blocks
// pointer events, and auto-dismisses after durationMs.

private final class IntentOverlayView: NSView {
  var targetRect: CGRect = .zero
  var isPoint: Bool = true
  var label: String?
  var pillOnTop: Bool = true

  override var isFlipped: Bool { true }

  override func draw(_ dirtyRect: NSRect) {
    super.draw(dirtyRect)
    guard let ctx = NSGraphicsContext.current?.cgContext else { return }
    ctx.saveGState()

    let accent = NSColor(calibratedRed: 0.22, green: 0.74, blue: 0.97, alpha: 1.0)
    let glow = NSColor(calibratedRed: 0.05, green: 0.65, blue: 0.91, alpha: 0.30)

    if isPoint {
      let cx = targetRect.midX
      let cy = targetRect.midY
      let outer = CGRect(x: cx - 22, y: cy - 22, width: 44, height: 44)
      let inner = CGRect(x: cx - 12, y: cy - 12, width: 24, height: 24)
      let dot = CGRect(x: cx - 3.5, y: cy - 3.5, width: 7, height: 7)

      ctx.setFillColor(glow.withAlphaComponent(0.14).cgColor)
      ctx.fillEllipse(in: outer)

      ctx.setStrokeColor(glow.cgColor)
      ctx.setLineWidth(5.0)
      ctx.strokeEllipse(in: outer)

      ctx.setStrokeColor(accent.cgColor)
      ctx.setLineWidth(2.2)
      ctx.strokeEllipse(in: inner)

      // Subtle crosshair ticks
      ctx.setStrokeColor(accent.withAlphaComponent(0.9).cgColor)
      ctx.setLineWidth(1.5)
      let tickGap: CGFloat = 14
      let tickEnd: CGFloat = 26
      ctx.move(to: CGPoint(x: cx - tickEnd, y: cy))
      ctx.addLine(to: CGPoint(x: cx - tickGap, y: cy))
      ctx.move(to: CGPoint(x: cx + tickGap, y: cy))
      ctx.addLine(to: CGPoint(x: cx + tickEnd, y: cy))
      ctx.move(to: CGPoint(x: cx, y: cy - tickEnd))
      ctx.addLine(to: CGPoint(x: cx, y: cy - tickGap))
      ctx.move(to: CGPoint(x: cx, y: cy + tickGap))
      ctx.addLine(to: CGPoint(x: cx, y: cy + tickEnd))
      ctx.strokePath()

      ctx.setFillColor(accent.cgColor)
      ctx.fillEllipse(in: dot)
    } else {
      let radius: CGFloat = 8.0
      let outerPath = NSBezierPath(roundedRect: targetRect.insetBy(dx: -2, dy: -2), xRadius: radius + 2, yRadius: radius + 2)
      glow.setStroke()
      outerPath.lineWidth = 6.0
      outerPath.stroke()

      let boxPath = NSBezierPath(roundedRect: targetRect, xRadius: radius, yRadius: radius)
      accent.withAlphaComponent(0.10).setFill()
      boxPath.fill()
      accent.setStroke()
      boxPath.lineWidth = 2.4
      boxPath.stroke()
    }

    if let text = label, !text.isEmpty {
      let attrs: [NSAttributedString.Key: Any] = [
        .font: NSFont.systemFont(ofSize: 12, weight: .semibold),
        .foregroundColor: NSColor.white,
      ]
      let nsText = text as NSString
      let textSize = nsText.size(withAttributes: attrs)
      let pillW = min(bounds.width - 8, textSize.width + 18)
      let pillH: CGFloat = 24
      let pillX = max(4, min(bounds.width - pillW - 4, targetRect.midX - pillW / 2))
      let pillY: CGFloat = pillOnTop ? max(4, targetRect.minY - pillH - 8) : min(bounds.height - pillH - 4, targetRect.maxY + 8)
      let pillRect = CGRect(x: pillX, y: pillY, width: pillW, height: pillH)

      let pillPath = NSBezierPath(roundedRect: pillRect, xRadius: 12, yRadius: 12)
      NSColor(calibratedRed: 0.06, green: 0.09, blue: 0.16, alpha: 0.90).setFill()
      pillPath.fill()
      accent.withAlphaComponent(0.75).setStroke()
      pillPath.lineWidth = 1.2
      pillPath.stroke()

      let drawRect = CGRect(
        x: pillRect.minX + 9,
        y: pillRect.minY + (pillH - textSize.height) / 2 - 0.5,
        width: pillW - 18,
        height: textSize.height
      )
      nsText.draw(in: drawRect, withAttributes: attrs)
    }

    ctx.restoreGState()
  }
}

final class IntentOverlayController {
  private var window: NSWindow?
  private var overlayView: IntentOverlayView?
  private var serial: UInt64 = 0

  var overlayWindowNumber: Int? { window?.windowNumber }

  func hide() {
    DispatchQueue.main.async { [weak self] in
      guard let self else { return }
      self.serial &+= 1
      self.window?.orderOut(nil)
    }
  }

  func show(x: Double, y: Double, w: Double? = nil, h: Double? = nil, label: String? = nil, durationMs: Int = 900) {
    let clampedMs = max(150, min(5000, durationMs))
    let cleanLabel = label.map { String($0.trimmingCharacters(in: .whitespacesAndNewlines).prefix(80)) }

    DispatchQueue.main.async { [weak self] in
      guard let self = self else { return }
      self.serial &+= 1
      let token = self.serial

      let isPoint: Bool
      let cgTarget: CGRect
      if let rw = w, let rh = h, rw > 1, rh > 1 {
        isPoint = false
        cgTarget = CGRect(x: x, y: y, width: rw, height: rh)
      } else {
        isPoint = true
        cgTarget = CGRect(x: x - 26, y: y - 26, width: 52, height: 52)
      }

      let hasLabel = !(cleanLabel ?? "").isEmpty
      let labelWidth: CGFloat = hasLabel ? min(320, CGFloat((cleanLabel ?? "").count) * 8.5 + 32) : 0
      let padX = max(CGFloat(16), (labelWidth - cgTarget.width) / 2 + 12)
      let padTop: CGFloat = hasLabel ? 40 : 16
      let padBottom: CGFloat = hasLabel ? 40 : 16

      // Determine primary display height to convert top-left CG coords to bottom-left AppKit coords.
      let primaryScreen = NSScreen.screens.first(where: { $0.frame.origin == .zero }) ?? NSScreen.main
      let primaryHeight = primaryScreen?.frame.height ?? CGDisplayBounds(CGMainDisplayID()).height

      let pillOnTop = cgTarget.minY >= 44
      let cgWinRect = CGRect(
        x: cgTarget.minX - padX,
        y: cgTarget.minY - (pillOnTop ? padTop : 16),
        width: cgTarget.width + padX * 2,
        height: cgTarget.height + (pillOnTop ? padTop + 16 : 16 + padBottom)
      )
      let appKitWinRect = CGRect(
        x: cgWinRect.minX,
        y: primaryHeight - (cgWinRect.minY + cgWinRect.height),
        width: cgWinRect.width,
        height: cgWinRect.height
      )

      let win: NSWindow
      let view: IntentOverlayView
      if let existing = self.window, let existingView = self.overlayView {
        win = existing
        view = existingView
        win.setFrame(appKitWinRect, display: false)
        view.frame = CGRect(origin: .zero, size: appKitWinRect.size)
      } else {
        win = NSWindow(contentRect: appKitWinRect, styleMask: [.borderless], backing: .buffered, defer: false)
        win.level = .statusBar
        win.isOpaque = false
        win.backgroundColor = .clear
        win.ignoresMouseEvents = true
        win.hasShadow = false
        win.isReleasedWhenClosed = false
        win.hidesOnDeactivate = false
        win.collectionBehavior = [.canJoinAllSpaces, .transient, .ignoresCycle]
        view = IntentOverlayView(frame: CGRect(origin: .zero, size: appKitWinRect.size))
        win.contentView = view
        self.window = win
        self.overlayView = view
      }

      view.isPoint = isPoint
      view.label = cleanLabel
      view.pillOnTop = pillOnTop
      view.targetRect = CGRect(
        x: cgTarget.minX - cgWinRect.minX,
        y: cgTarget.minY - cgWinRect.minY,
        width: cgTarget.width,
        height: cgTarget.height
      )
      view.needsDisplay = true
      // Non-activating presentation: never steals focus or key status.
      win.orderFrontRegardless()

      DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(clampedMs)) { [weak self] in
        guard let self = self, self.serial == token else { return }
        self.window?.orderOut(nil)
      }
    }
  }
}

let intentOverlay = IntentOverlayController()

func handleOverlay(_ req: [String: Any]) -> [String: Any] {
  guard let x = num(req["x"]), let y = num(req["y"]) else {
    return ["ok": false, "error": "x and y are required"]
  }
  let w = num(req["w"]) ?? num(req["width"])
  let h = num(req["h"]) ?? num(req["height"])
  let label = req["label"] as? String
  let durationMs = max(150, min(5000, Int(num(req["durationMs"]) ?? 900)))
  intentOverlay.show(x: x, y: y, w: w, h: h, label: label, durationMs: durationMs)
  var res: [String: Any] = ["ok": true, "x": x, "y": y, "durationMs": durationMs]
  if let w = w, let h = h { res["w"] = w; res["h"] = h }
  if let label = label { res["label"] = label }
  return res
}
