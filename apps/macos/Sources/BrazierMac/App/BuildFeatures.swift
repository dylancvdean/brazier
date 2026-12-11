enum BuildFeatures {
    #if BRAZIER_VOICE
    static let voice = true
    #else
    static let voice = false
    #endif
}
