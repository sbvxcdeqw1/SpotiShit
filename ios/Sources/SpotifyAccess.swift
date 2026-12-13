import AuthenticationServices
import Combine
import CryptoKit
import Foundation
import Security
import UIKit

struct SpotifyTrack: Decodable {
    struct Artist: Decodable { let name: String }
    struct Album: Decodable {
        struct Image: Decodable { let url: URL }
        let images: [Image]
    }

    let id: String
    let name: String
    let artists: [Artist]
    let album: Album
}

@MainActor
final class SpotifyAccess: NSObject, ObservableObject, ASWebAuthenticationPresentationContextProviding {
    static let shared = SpotifyAccess()
    static let redirect = "spotishit-ios://callback"

    @Published private(set) var connected = false
    private let network = URLSession(configuration: .ephemeral)
    private var webSession: ASWebAuthenticationSession?
    private var token: Token?
    private var clientID = ""
    private var refresh: Task<Token, Error>?
    private struct SavedSession: Codable {
        let clientID: String
        let refreshToken: String
    }

    private static let keychainItem: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: "io.github.sbvxcdeqw1.spotishit",
        kSecAttrAccount as String: "spotify-refresh"
    ]

    private struct Token: Decodable {
        let accessToken: String
        let refreshToken: String?
        let expiresIn: TimeInterval
    }

    private var expiresAt = Date.distantPast
    private var refreshToken: String?

    private override init() {
        super.init()
        var item = Self.keychainItem
        item[kSecReturnData as String] = true
        item[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        if SecItemCopyMatching(item as CFDictionary, &result) == errSecSuccess,
           let data = result as? Data, let saved = try? JSONDecoder().decode(SavedSession.self, from: data) {
            clientID = saved.clientID
            refreshToken = saved.refreshToken
            connected = true
        }
    }

    func signOut() {
        refresh?.cancel()
        refresh = nil
        token = nil
        refreshToken = nil
        expiresAt = .distantPast
        connected = false
        SecItemDelete(Self.keychainItem as CFDictionary)
    }

    func signIn(clientID: String) async throws {
        let clientID = clientID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard clientID.count == 32, clientID.utf8.allSatisfy({
            (48...57).contains($0) || (65...70).contains($0) || (97...102).contains($0)
        }) else { throw SpotifyError.clientID }
        let state = UUID().uuidString
        let verifier = UUID().uuidString + UUID().uuidString
        let challenge = Data(SHA256.hash(data: Data(verifier.utf8))).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
        var authorization = URLComponents(string: "https://accounts.spotify.com/authorize")!
        authorization.queryItems = [
            .init(name: "client_id", value: clientID), .init(name: "response_type", value: "code"),
            .init(name: "redirect_uri", value: Self.redirect), .init(name: "state", value: state),
            .init(name: "scope", value: "streaming"),
            .init(name: "code_challenge_method", value: "S256"), .init(name: "code_challenge", value: challenge)
        ]
        let callback: URL = try await withCheckedThrowingContinuation { continuation in
            let session = ASWebAuthenticationSession(url: authorization.url!, callbackURLScheme: "spotishit-ios") {
                url, error in
                if let url { continuation.resume(returning: url) }
                else { continuation.resume(throwing: error ?? SpotifyError.callback) }
            }
            session.presentationContextProvider = self
            webSession = session
            if !session.start() { continuation.resume(throwing: SpotifyError.callback) }
        }
        defer { webSession = nil }
        let values = URLComponents(url: callback, resolvingAgainstBaseURL: false)?.queryItems
        guard callback.scheme == "spotishit-ios", callback.host == "callback", callback.path.isEmpty,
              values?.first(where: { $0.name == "state" })?.value == state,
              let code = values?.first(where: { $0.name == "code" })?.value else {
            throw SpotifyError.callback
        }
        let token = try await requestToken([
            "grant_type": "authorization_code", "code": code, "redirect_uri": Self.redirect,
            "client_id": clientID, "code_verifier": verifier
        ])
        self.clientID = clientID
        refreshToken = nil
        store(token)
    }

    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            .flatMap { $0.windows }.first(where: \.isKeyWindow) ?? ASPresentationAnchor()
    }

    func accessToken() async throws -> String {
        if let token, expiresAt.timeIntervalSinceNow > 60 { return token.accessToken }
        guard let refreshToken else { throw SpotifyError.signIn }
        if let refresh { return try await refresh.value.accessToken }
        let task = Task {
            try await requestToken([
                "grant_type": "refresh_token", "refresh_token": refreshToken, "client_id": clientID
            ])
        }
        refresh = task
        defer { refresh = nil }
        do {
            let token = try await task.value
            guard !task.isCancelled else { throw CancellationError() }
            store(token)
            return token.accessToken
        } catch SpotifyError.response(400) {
            signOut()
            throw SpotifyError.signIn
        }
    }

    func track(from input: String) async throws -> SpotifyTrack {
        let input = input.trimmingCharacters(in: .whitespacesAndNewlines)
        let id: String
        if let url = URL(string: input), url.scheme == "https", url.host == "open.spotify.com",
           url.pathComponents.dropLast().last == "track" {
            id = url.lastPathComponent
        } else if input.hasPrefix("spotify:track:") {
            id = String(input.dropFirst("spotify:track:".count))
        } else {
            id = input
        }
        guard id.utf8.count == 22, id.utf8.allSatisfy({
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0)
        }) else { throw SpotifyError.trackLink }
        var request = URLRequest(url: URL(string: "https://api.spotify.com/v1/tracks/\(id)")!, timeoutInterval: 15)
        let token = try await accessToken()
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        return try await response(SpotifyTrack.self, request: request)
    }

    private func requestToken(_ form: [String: String]) async throws -> Token {
        var request = URLRequest(url: URL(string: "https://accounts.spotify.com/api/token")!, timeoutInterval: 15)
        request.httpMethod = "POST"
        request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        var body = URLComponents()
        body.queryItems = form.map { URLQueryItem(name: $0.key, value: $0.value) }
        request.httpBody = body.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B").data(using: .utf8)
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try await response(Token.self, request: request, decoder: decoder)
    }

    private func response<T: Decodable>(_ type: T.Type, request: URLRequest,
                                         decoder: JSONDecoder = JSONDecoder()) async throws -> T {
        let (data, response) = try await network.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else { throw SpotifyError.response(status) }
        return try decoder.decode(type, from: data)
    }

    private func store(_ token: Token) {
        self.token = token
        refreshToken = token.refreshToken ?? refreshToken
        expiresAt = Date().addingTimeInterval(token.expiresIn)
        connected = true
        guard let refreshToken,
              let data = try? JSONEncoder().encode(SavedSession(clientID: clientID, refreshToken: refreshToken))
        else { return }
        let attributes: [String: Any] = [kSecValueData as String: data]
        if SecItemUpdate(Self.keychainItem as CFDictionary, attributes as CFDictionary) == errSecItemNotFound {
            var item = Self.keychainItem
            item[kSecValueData as String] = data
            item[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            SecItemAdd(item as CFDictionary, nil)
        }
    }
}

private enum SpotifyError: LocalizedError {
    case clientID, callback, signIn, trackLink, response(Int)

    var errorDescription: String? {
        switch self {
        case .clientID: "Введи Client ID из Spotify Developer Dashboard."
        case .callback: "Spotify не завершил вход."
        case .signIn: "Сначала подключи Spotify на iPhone."
        case .trackLink: "Вставь ссылку Spotify на трек."
        case .response(let status): "Spotify отклонил запрос (HTTP \(status))."
        }
    }
}
