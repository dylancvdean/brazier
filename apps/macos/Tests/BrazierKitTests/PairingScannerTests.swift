import CoreImage.CIFilterBuiltins
import Vision
import XCTest
@testable import BrazierKit
@testable import BrazierMac

final class PairingScannerTests: XCTestCase {
    func testCameraDecoderReadsAnInvitationAndPreservesItsCertificatePin() throws {
        let text = #"brazier-pairing:{"version":1,"origin":"https://100.80.2.3:7614","pairingId":"invite","code":"code","hostName":"Studio","scopes":["inference"],"expiresAt":2000000000,"certificateSha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#
        let qr = CIFilter.qrCodeGenerator()
        qr.message = Data(text.utf8)
        let output = try XCTUnwrap(qr.outputImage?.transformed(by: CGAffineTransform(scaleX: 6, y: 6)))
        let image = try XCTUnwrap(CIContext().createCGImage(output, from: output.extent))
        let decoded = try XCTUnwrap(QRCodeCapture.readQRCode(from: VNImageRequestHandler(cgImage: image)))
        XCTAssertEqual(decoded, text)
        XCTAssertEqual(try PairingInvite.parse(decoded).certificateSha256, String(repeating: "a", count: 64))
    }
}
