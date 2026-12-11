// Generates Resources/MaNongImeMenu.pdf, the input menu / menu bar icon.
//
// Sam's panda (Resources/MaNongIme.icns) redrawn in the system input source style: a black
// rounded badge with the panda's head (ears and face) cut out and its eye patches left in,
// used as a template image (TISIconIsTemplate) so macOS tints it for light, dark and selected
// menus. The system's own landscape badges (拼, あ, A) are drawn by macOS from a text label
// (TISIconLabels); an image icon is always drawn in a 16 x 16 pt square, so this badge is square.
// Shapes are measured on the 256 px app icon (y down) and scaled into the badge.
// Run from the macOS platform directory (CGPath boolean operations need macOS 13+):
//
//   swift scripts/generate-menu-icon.swift Resources/MaNongImeMenu.pdf
import AppKit

let output = URL(fileURLWithPath: CommandLine.arguments.count > 1
    ? CommandLine.arguments[1] : "Resources/MaNongImeMenu.pdf")

let side: CGFloat = 16          // menu icons are drawn in a 16 x 16 pt square
let cornerRadius: CGFloat = 4   // close to the system badges' corners at this size
let headHeight: CGFloat = 12.4  // ears to chin, leaving the badge a margin like the system glyphs

// Panda geometry on the 256 px icon, y down.
let earRadius: CGFloat = 35.5
let ears = [CGPoint(x: 67.5, y: 65.5), CGPoint(x: 187.5, y: 65.5)]
let faceCentre = CGPoint(x: 127, y: 141.5)
let faceRadii = CGSize(width: 88, height: 78.5)
let eyeRadii = CGSize(width: 35, height: 23)
let eyes: [(centre: CGPoint, degrees: CGFloat)] = [
    (CGPoint(x: 83.3, y: 144.4), -52),
    (CGPoint(x: 170.3, y: 144.4), 53),
]

func ellipse(_ centre: CGPoint, _ radii: CGSize, degrees: CGFloat = 0) -> CGPath {
    var t = CGAffineTransform(translationX: centre.x, y: centre.y).rotated(by: degrees * .pi / 180)
    return CGPath(
        ellipseIn: CGRect(x: -radii.width, y: -radii.height, width: radii.width * 2, height: radii.height * 2),
        transform: &t
    )
}

var head = ellipse(faceCentre, faceRadii)
for ear in ears {
    head = head.union(ellipse(ear, CGSize(width: earRadius, height: earRadius)))
}
var cut = head
for eye in eyes {
    cut = cut.subtracting(ellipse(eye.centre, eyeRadii, degrees: eye.degrees))
}

// Icon space (y down) to the badge (PDF, y up), centred on the head's bounds.
let bounds = head.boundingBoxOfPath
let scale = headHeight / bounds.height
var place = CGAffineTransform(translationX: side / 2, y: side / 2)
    .scaledBy(x: scale, y: -scale)
    .translatedBy(x: -bounds.midX, y: -bounds.midY)
let pandaCut = cut.copy(using: &place)!

let badge = CGPath(
    roundedRect: CGRect(x: 0, y: 0, width: side, height: side),
    cornerWidth: cornerRadius,
    cornerHeight: cornerRadius,
    transform: nil
)
let icon = badge.subtracting(pandaCut)

var mediaBox = CGRect(x: 0, y: 0, width: side, height: side)
guard let ctx = CGContext(output as CFURL, mediaBox: &mediaBox, nil) else {
    fatalError("cannot create \(output.path)")
}
ctx.beginPDFPage(nil)
ctx.setFillColor(NSColor.black.cgColor)
ctx.addPath(icon)
ctx.fillPath()
ctx.endPDFPage()
ctx.closePDF()
print("wrote \(output.path)")
