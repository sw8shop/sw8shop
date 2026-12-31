import ImageIO
import PhotosUI
import UniformTypeIdentifiers

/// The files for a file field of the page: photos and videos of the library, or files. WebKit's own menu would also
/// offer the camera.
final class Picker: NSObject, PHPickerViewControllerDelegate, UIDocumentPickerDelegate {
    /// WebKit reads a file when the page does, so they stay until the next start of the app.
    private static let folder: URL = {
        let folder = FileManager.default.temporaryDirectory.appending(path: "picked")
        try? FileManager.default.removeItem(at: folder)
        return folder
    }()

    private let several: Bool
    /// WebKit ends the app if it gets no answer.
    private var done: (([URL]?) -> Void)?
    /// Nobody else keeps this while iOS shows its views.
    private var own: Picker?

    init(several: Bool, done: @escaping ([URL]?) -> Void) {
        self.several = several
        self.done = done
        super.init()
        own = self
    }

    private func finish(_ files: [URL]) {
        done?(files.isEmpty ? nil : files)
        done = nil
        own = nil
    }

    func show(from owner: UIViewController) {
        let menu = UIAlertController(title: nil, message: nil, preferredStyle: .actionSheet)
        menu.addAction(UIAlertAction(title: "Photo Library", style: .default) { _ in
            var library = PHPickerConfiguration()
            library.selectionLimit = self.several ? 0 : 1
            // They go in the order of the taps.
            library.selection = .ordered
            // JPEG for HEIC.
            library.preferredAssetRepresentationMode = .compatible
            let picker = PHPickerViewController(configuration: library)
            picker.delegate = self
            // A swipe would close it without a word to the delegate.
            picker.isModalInPresentation = true
            owner.present(picker, animated: true)
        })
        menu.addAction(UIAlertAction(title: "Choose Files", style: .default) { _ in
            let picker = UIDocumentPickerViewController(forOpeningContentTypes: [.item], asCopy: true)
            picker.allowsMultipleSelection = self.several
            picker.delegate = self
            picker.isModalInPresentation = true
            owner.present(picker, animated: true)
        })
        menu.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in self.finish([]) })
        // An iPad shows it beside a place.
        menu.popoverPresentationController?.sourceView = owner.view
        menu.popoverPresentationController?.sourceRect = CGRect(x: owner.view.bounds.midX, y: owner.view.bounds.maxY, width: 0, height: 0)
        owner.present(menu, animated: true)
    }

    func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
        picker.dismiss(animated: true)
        var files = [URL?](repeating: nil, count: results.count)
        let all = DispatchGroup()
        for (at, item) in results.map(\.itemProvider).enumerated() {
            let types = item.registeredTypeIdentifiers.compactMap { UTType($0) }
            let photo = types.first { $0.conforms(to: .jpeg) } ?? types.first { $0.conforms(to: .image) || $0.conforms(to: .movie) }
            guard let type = photo ?? types.first else { continue }
            all.enter()
            item.loadFileRepresentation(forTypeIdentifier: type.identifier) { file, _ in
                // iOS deletes the file after this.
                let kept = file.flatMap { Self.keep($0, name: item.suggestedName) }
                DispatchQueue.main.async {
                    files[at] = kept
                    all.leave()
                }
            }
        }
        all.notify(queue: .main) { self.finish(files.compactMap { $0 }) }
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt files: [URL]) {
        DispatchQueue.global().async {
            let kept = files.compactMap { Self.keep($0, name: nil) }
            DispatchQueue.main.async { self.finish(kept) }
        }
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) { finish([]) }

    /// A file of our own under its name. Agents read no HEIC, so that becomes a JPEG.
    private static func keep(_ file: URL, name: String?) -> URL? {
        let ending = file.pathExtension
        var name = name ?? file.deletingPathExtension().lastPathComponent
        if name.lowercased().hasSuffix("." + ending.lowercased()) { name.removeLast(ending.count + 1) }
        let place = folder.appending(path: UUID().uuidString)
        do {
            try FileManager.default.createDirectory(at: place, withIntermediateDirectories: true)
            if UTType(filenameExtension: ending)?.conforms(to: .heif) == true || ending.lowercased() == "heic" {
                let photo = place.appending(path: name + ".jpg")
                if let source = CGImageSourceCreateWithURL(file as CFURL, nil),
                   let to = CGImageDestinationCreateWithURL(photo as CFURL, UTType.jpeg.identifier as CFString, 1, nil) {
                    CGImageDestinationAddImageFromSource(to, source, 0, [kCGImageDestinationLossyCompressionQuality: 0.9] as CFDictionary)
                    if CGImageDestinationFinalize(to) { return photo }
                }
            }
            let kept = place.appending(path: ending.isEmpty ? name : "\(name).\(ending)")
            try FileManager.default.moveItem(at: file, to: kept)
            return kept
        } catch {
            return nil
        }
    }
}

/// iOS's sheet that moves a downloaded file or folder to a place of the user, without reading it into memory.
final class Export: NSObject, UIDocumentPickerDelegate {
    private let done: () -> Void
    /// Nobody else keeps this while iOS shows its view.
    private var own: Export?

    private init(_ done: @escaping () -> Void) {
        self.done = done
        super.init()
        own = self
    }

    static func show(_ file: URL, from owner: UIViewController, done: @escaping () -> Void) {
        let export = Export(done)
        let picker = UIDocumentPickerViewController(forExporting: [file])
        picker.delegate = export
        // A swipe would close it without a word to the delegate.
        picker.isModalInPresentation = true
        var top = owner
        while let shown = top.presentedViewController { top = shown }
        top.present(picker, animated: true)
    }

    private func finish() {
        done()
        own = nil
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt files: [URL]) { finish() }
    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) { finish() }
}
