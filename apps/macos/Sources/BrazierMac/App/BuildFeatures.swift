enum BuildFeatures {
    /// The legacy Swift voice screen uses the removed PersonaPlex/Moshi binary
    /// protocol and transcript routing. Hide it until a direct OpenAI Realtime
    /// duplex client is implemented; the daemon rejects non-duplex clients.
    static let voice = false
}
