import AppKit
import BrazierKit
import SwiftUI
import XCTest
@testable import BrazierMac

final class ChatModelPickerTests: XCTestCase {
    private func models() throws -> [Model] {
        let data = Data("""
        [
          {"id":"gguf-ext:12:Atlas-Q4-00001-of-00003.GGUF","engine":"llama.cpp",
           "capabilities":{"output_modalities":["text"],"input_modalities":["text","image"],
                           "tools":true,"max_context_length":32768}},
          {"id":"mlx:studio/Atlas-8B","engine":"MLX"},
          {"id":"remote:lab/Atlas-8B","engine":"OpenAI"}
        ]
        """.utf8)
        return try JSONDecoder().decode([Model].self, from: data)
    }

    func testModelTitlesKeepQuantizationAndDistinguishSources() throws {
        let choices = try models()
        XCTAssertEqual(choices.map(\.pickerTitle), ["Atlas-Q4", "Atlas-8B", "Atlas-8B"])
        XCTAssertTrue(choices[0].pickerDetail.contains("External library"))
        XCTAssertTrue(choices[1].pickerDetail.contains("studio"))
        XCTAssertTrue(choices[2].pickerDetail.contains("Remote"))
    }

    func testSearchMatchesAllTermsAcrossCapabilitiesEngineAndId() throws {
        let choices = try models()
        XCTAssertEqual(choices.filter { $0.matchesPickerQuery("  ATLAS vision llama  tools ") }.map(\.id),
                       [choices[0].id])
        XCTAssertFalse(choices[1].matchesPickerQuery("mlx vision"))
        XCTAssertTrue(choices.allSatisfy { $0.matchesPickerQuery("   ") })
    }

    func testPickerFitsLongModelIdentifiersAndLargeLibraries() async throws {
        let data = try JSONSerialization.data(withJSONObject: (0..<80).map {
            ["id": "mlx:studio/\(String(repeating: "long-name-", count: 20))\($0)", "engine": "MLX"]
        })
        let library = try JSONDecoder().decode([Model].self, from: data)
        await MainActor.run {
            _ = NSApplication.shared
            let store = AppStore(daemon: LocalDaemon())
            store.models = library
            store.model = library[50].id
            let view = NSHostingView(rootView: ChatModelPicker(store: store) {})
            XCTAssertLessThanOrEqual(view.fittingSize.width, 420)
            XCTAssertLessThanOrEqual(view.fittingSize.height, 400)
            XCTAssertGreaterThan(view.fittingSize.height, 250)
        }
    }
}
