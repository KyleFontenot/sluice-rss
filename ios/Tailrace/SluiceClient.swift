import Foundation

/// Talks to a Sluice server. Phase 0 only knows the health check.
struct SluiceClient: Sendable {
    let baseURL: URL

    struct Health: Decodable, Sendable {
        let status: String
        let version: String
    }

    enum ClientError: LocalizedError {
        case invalidAddress
        case badStatus(Int)

        var errorDescription: String? {
            switch self {
            case .invalidAddress: "That doesn't look like a server address."
            case .badStatus(let code): "The server answered with HTTP \(code)."
            }
        }
    }

    /// Accepts "sluice.example.com" or a full URL; assumes https when no scheme is given.
    init(address: String) throws {
        var text = address.trimmingCharacters(in: .whitespacesAndNewlines)
        while text.hasSuffix("/") { text.removeLast() }
        if !text.contains("://") { text = "https://" + text }
        guard let url = URL(string: text), url.host() != nil else { throw ClientError.invalidAddress }
        baseURL = url
    }

    func health() async throws -> Health {
        var request = URLRequest(url: baseURL.appending(path: "healthz"))
        request.timeoutInterval = 10
        let (data, response) = try await URLSession.shared.data(for: request)
        if let http = response as? HTTPURLResponse, http.statusCode != 200 {
            throw ClientError.badStatus(http.statusCode)
        }
        return try JSONDecoder().decode(Health.self, from: data)
    }
}
