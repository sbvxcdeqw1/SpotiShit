import CarPlay
import Combine
import UIKit

@MainActor
final class CarPlaySceneDelegate: UIResponder, CPTemplateApplicationSceneDelegate {
    private var tracksObserver: AnyCancellable?
    private var interfaceController: CPInterfaceController?

    func templateApplicationScene(
        _ scene: CPTemplateApplicationScene, didConnect interfaceController: CPInterfaceController
    ) {
        self.interfaceController = interfaceController
        let model = PlayerModel.shared
        let library = CPListTemplate(title: "SpotiShit", sections: sections(model.tracks))
        interfaceController.setRootTemplate(library, animated: false, completion: nil)
        tracksObserver = model.$tracks.sink { [weak self, weak library] tracks in
            library?.updateSections(self?.sections(tracks) ?? [])
        }
    }

    func templateApplicationScene(
        _ scene: CPTemplateApplicationScene, didDisconnectInterfaceController interfaceController: CPInterfaceController
    ) {
        tracksObserver = nil
        self.interfaceController = nil
    }

    private func sections(_ tracks: [Track]) -> [CPListSection] {
        let items: [CPListItem] = tracks.isEmpty
            ? [CPListItem(text: "Добавь музыку на iPhone", detailText: nil)]
            : tracks.prefix(CPListTemplate.maximumItemCount).map { track in
                let item = CPListItem(text: track.title, detailText: track.artist)
                item.handler = { [weak self] _, completion in
                    Task { @MainActor in
                        PlayerModel.shared.play(track.id)
                        self?.interfaceController?.pushTemplate(
                            CPNowPlayingTemplate.shared, animated: true, completion: nil
                        )
                        completion()
                    }
                }
                return item
            }
        return [CPListSection(items: items)]
    }
}
