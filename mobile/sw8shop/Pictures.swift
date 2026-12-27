import UIKit

/// The pictures of a message, full screen. In Quick Look a swipe down does not close them, and a double tap selects text.
final class Pictures: UIPageViewController, UIPageViewControllerDataSource, UIPageViewControllerDelegate,
    UIGestureRecognizerDelegate {
    fileprivate struct Picture: Decodable {
        let name: String
        /// The file, in base64. `nil`: it is gone.
        let data: Data?
    }
    private struct Sent: Decodable {
        let at: Int
        let pictures: [Picture]
    }

    private static let ground = UIColor(hex: 0x2b2019)
    fileprivate static let text = UIColor(hex: 0xf3e7d3)

    private let pictures: [Picture]
    private let bar = UIView()
    private let name = UILabel()
    private let place = UILabel()
    private let share = UIButton(type: .system)
    private var page: PicturePage { viewControllers![0] as! PicturePage }

    /// `json` is a message of the page: `{ at, pictures: [{ name, data }] }`.
    static func show(_ json: String, from owner: UIViewController) {
        // A second tap while the first opens.
        guard owner.presentedViewController == nil,
              let sent = try? JSONDecoder().decode(Sent.self, from: Data(json.utf8)),
              sent.pictures.indices.contains(sent.at) else { return }
        owner.present(Pictures(sent), animated: true)
    }

    private init(_ sent: Sent) {
        pictures = sent.pictures
        super.init(transitionStyle: .scroll, navigationOrientation: .horizontal, options: [.interPageSpacing: 24])
        // The page stays visible behind the ground while a swipe down fades it.
        modalPresentationStyle = .overFullScreen
        modalPresentationCapturesStatusBarAppearance = true
        modalTransitionStyle = .crossDissolve
        setViewControllers([PicturePage(pictures[sent.at], sent.at, of: pictures.count)], direction: .forward, animated: false)
    }

    required init?(coder: NSCoder) { fatalError() }

    override var preferredStatusBarStyle: UIStatusBarStyle { .lightContent }
    override var prefersStatusBarHidden: Bool { bar.alpha == 0 }

    override func viewDidLoad() {
        super.viewDidLoad()
        dataSource = self
        delegate = self
        view.backgroundColor = Self.ground
        view.accessibilityViewIsModal = true

        let close = UIButton(type: .system, primaryAction: UIAction { [unowned self] _ in dismiss(animated: true) })
        close.setImage(UIImage(systemName: "xmark"), for: .normal)
        close.accessibilityLabel = "Close"
        share.setImage(UIImage(systemName: "square.and.arrow.up"), for: .normal)
        share.accessibilityLabel = "Share"
        share.addAction(UIAction { [unowned self] _ in send() }, for: .primaryActionTriggered)
        name.font = .preferredFont(forTextStyle: .subheadline)
        name.lineBreakMode = .byTruncatingMiddle
        place.font = .preferredFont(forTextStyle: .caption2)
        for label in [name, place] {
            label.textColor = Self.text
            label.textAlignment = .center
            label.adjustsFontForContentSizeCategory = true
        }
        let words = UIStackView(arrangedSubviews: [name, place])
        words.axis = .vertical
        bar.backgroundColor = Self.ground.withAlphaComponent(0.8)
        bar.tintColor = Self.text
        // Larger text does not fit in its height.
        bar.maximumContentSizeCategory = .extraLarge
        view.addSubview(bar)
        bar.translatesAutoresizingMaskIntoConstraints = false
        let safe = view.safeAreaLayoutGuide
        for part in [close, words, share] {
            part.translatesAutoresizingMaskIntoConstraints = false
            bar.addSubview(part)
            part.centerYAnchor.constraint(equalTo: safe.topAnchor, constant: 22).isActive = true
        }
        for button in [close, share] {
            button.widthAnchor.constraint(equalToConstant: 44).isActive = true
            button.heightAnchor.constraint(equalToConstant: 44).isActive = true
        }
        NSLayoutConstraint.activate([
            bar.topAnchor.constraint(equalTo: view.topAnchor),
            bar.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            bar.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            bar.bottomAnchor.constraint(equalTo: safe.topAnchor, constant: 44),
            close.leadingAnchor.constraint(equalTo: safe.leadingAnchor, constant: 4),
            share.trailingAnchor.constraint(equalTo: safe.trailingAnchor, constant: -4),
            words.leadingAnchor.constraint(equalTo: close.trailingAnchor, constant: 8),
            words.trailingAnchor.constraint(equalTo: share.leadingAnchor, constant: -8),
        ])

        let twice = UITapGestureRecognizer(target: self, action: #selector(zoom))
        twice.numberOfTapsRequired = 2
        let once = UITapGestureRecognizer(target: self, action: #selector(toggle))
        once.require(toFail: twice)
        once.delegate = self
        let down = UIPanGestureRecognizer(target: self, action: #selector(pull))
        down.delegate = self
        [twice, once, down].forEach(view.addGestureRecognizer)
        named()
    }

    private func named() {
        let picture = pictures[page.index]
        name.text = picture.name
        place.text = "\(page.index + 1) of \(pictures.count)"
        place.isHidden = pictures.count == 1
        share.isEnabled = picture.data != nil
    }

    @objc private func zoom(_ tap: UITapGestureRecognizer) { page.zoom(at: tap) }

    @objc private func toggle() {
        UIView.animate(withDuration: 0.2) {
            self.bar.alpha = self.bar.alpha == 0 ? 1 : 0
            self.setNeedsStatusBarAppearanceUpdate()
        }
    }

    @objc private func pull(_ pan: UIPanGestureRecognizer) {
        let y = max(0, pan.translation(in: view).y)
        let still = UIAccessibility.isReduceMotionEnabled
        switch pan.state {
        case .changed:
            if !still { page.view.transform = CGAffineTransform(translationX: 0, y: y) }
            view.backgroundColor = Self.ground.withAlphaComponent(max(0.2, 1 - y / 400))
        case .ended where y >= 100:
            dismiss(animated: true)
        case .ended, .cancelled, .failed:
            UIView.animate(withDuration: 0.2) {
                self.page.view.transform = .identity
                self.view.backgroundColor = Self.ground
            }
        default: break
        }
    }

    func gestureRecognizerShouldBegin(_ gesture: UIGestureRecognizer) -> Bool {
        guard let pan = gesture as? UIPanGestureRecognizer else { return true }
        let speed = pan.velocity(in: view)
        return !page.zoomed && speed.y > abs(speed.x)
    }

    /// A tap on a button of the bar is not one on the picture.
    func gestureRecognizer(_ gesture: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
        touch.view?.isDescendant(of: bar) != true
    }

    override func accessibilityPerformEscape() -> Bool {
        dismiss(animated: true)
        return true
    }

    private func send() {
        let picture = pictures[page.index]
        // Others take the name from the file. A name with a path would leave the folder.
        let folder = FileManager.default.temporaryDirectory.appending(path: "shared")
        let file = folder.appending(path: picture.name.replacingOccurrences(of: "/", with: "-"))
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        guard let data = picture.data, (try? data.write(to: file)) != nil else { return }
        let sheet = UIActivityViewController(activityItems: [file], applicationActivities: nil)
        sheet.completionWithItemsHandler = { _, _, _, _ in try? FileManager.default.removeItem(at: folder) }
        sheet.popoverPresentationController?.sourceView = share
        present(sheet, animated: true)
    }

    private func page(_ index: Int) -> UIViewController? {
        pictures.indices.contains(index) ? PicturePage(pictures[index], index, of: pictures.count) : nil
    }

    func pageViewController(_: UIPageViewController, viewControllerBefore page: UIViewController) -> UIViewController? {
        self.page((page as! PicturePage).index - 1)
    }

    func pageViewController(_: UIPageViewController, viewControllerAfter page: UIViewController) -> UIViewController? {
        self.page((page as! PicturePage).index + 1)
    }

    func pageViewController(_: UIPageViewController, didFinishAnimating: Bool,
                            previousViewControllers: [UIViewController], transitionCompleted: Bool) { named() }
}

/// One of them, which a pinch or a double tap makes larger.
private final class PicturePage: UIViewController, UIScrollViewDelegate {
    let index: Int
    private let scroll = UIScrollView()
    private let image: UIImageView
    private var laid = CGSize.zero

    var zoomed: Bool { scroll.zoomScale > 1.01 }

    init(_ picture: Pictures.Picture, _ index: Int, of count: Int) {
        self.index = index
        image = UIImageView(image: picture.data.flatMap(UIImage.init(data:)))
        super.init(nibName: nil, bundle: nil)
        image.isAccessibilityElement = image.image != nil
        image.accessibilityTraits = .image
        image.accessibilityLabel = count == 1 ? picture.name : "\(picture.name), \(index + 1) of \(count)"
    }

    required init?(coder: NSCoder) { fatalError() }

    override func loadView() { view = scroll }

    override func viewDidLoad() {
        super.viewDidLoad()
        scroll.delegate = self
        scroll.maximumZoomScale = image.image == nil ? 1 : 8
        scroll.contentInsetAdjustmentBehavior = .never
        scroll.showsHorizontalScrollIndicator = false
        scroll.showsVerticalScrollIndicator = false
        scroll.addSubview(image)
        guard image.image == nil else { return }
        let gone = UILabel()
        gone.text = "This picture is no longer there."
        gone.font = .preferredFont(forTextStyle: .body)
        gone.adjustsFontForContentSizeCategory = true
        gone.textColor = Pictures.text
        gone.numberOfLines = 0
        gone.textAlignment = .center
        gone.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(gone)
        NSLayoutConstraint.activate([
            gone.centerXAnchor.constraint(equalTo: scroll.frameLayoutGuide.centerXAnchor),
            gone.centerYAnchor.constraint(equalTo: scroll.frameLayoutGuide.centerYAnchor),
            gone.widthAnchor.constraint(lessThanOrEqualTo: scroll.frameLayoutGuide.widthAnchor, constant: -48),
        ])
    }

    /// Fits it when it opens and when the phone turns.
    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        let room = scroll.bounds.size
        guard room != laid, let size = image.image?.size, size.width > 0, size.height > 0 else { return }
        laid = room
        scroll.zoomScale = 1
        let scale = min(room.width / size.width, room.height / size.height)
        image.frame = CGRect(x: 0, y: 0, width: size.width * scale, height: size.height * scale)
        scroll.contentSize = image.frame.size
        center()
    }

    private func center() {
        let x = max(0, (scroll.bounds.width - image.frame.width) / 2), y = max(0, (scroll.bounds.height - image.frame.height) / 2)
        scroll.contentInset = UIEdgeInsets(top: y, left: x, bottom: y, right: x)
    }

    func zoom(at tap: UITapGestureRecognizer) {
        guard image.image != nil else { return }
        let moves = !UIAccessibility.isReduceMotionEnabled
        if zoomed { return scroll.setZoomScale(1, animated: moves) }
        let at = tap.location(in: image), room = scroll.bounds.size
        scroll.zoom(to: CGRect(x: at.x - room.width / 5, y: at.y - room.height / 5, width: room.width / 2.5,
                               height: room.height / 2.5), animated: moves)
    }

    func viewForZooming(in _: UIScrollView) -> UIView? { image }
    func scrollViewDidZoom(_: UIScrollView) { center() }
}
