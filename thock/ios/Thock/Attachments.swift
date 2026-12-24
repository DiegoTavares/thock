import PhotosUI
import SwiftUI
import ThockKit
import UIKit

/// The pictures attached to a capture (V39 §7.1): thumbnails above the
/// chips, each removable with a tap. The keyboard bar's Photo and Camera
/// buttons open the library and the camera (council round 2). Every picture
/// is downsized as it arrives, so what the strip shows is what will be
/// written.
struct AttachmentStrip: View {
    @Binding var images: [ImageAttachment]
    @Binding var choosingPhoto: Bool
    @Binding var takingPicture: Bool
    @State private var picked: [PhotosPickerItem] = []

    static let limit = 4

    var body: some View {
        HStack(spacing: 10) {
            ForEach(Array(images.enumerated()), id: \.offset) { index, image in
                Button {
                    images.remove(at: index)
                    UISelectionFeedbackGenerator().selectionChanged()
                } label: {
                    ZStack(alignment: .topTrailing) {
                        if let thumbnail = UIImage(data: image.bytes) {
                            Image(uiImage: thumbnail)
                                .resizable()
                                .scaledToFill()
                                .frame(width: 52, height: 52)
                                .clipShape(RoundedRectangle(cornerRadius: 10))
                        } else {
                            RoundedRectangle(cornerRadius: 10).fill(Theme.rule).frame(width: 52, height: 52)
                        }
                        Image(systemName: "xmark.circle.fill")
                            .font(.system(size: 14))
                            .foregroundStyle(Theme.ink, Theme.surface)
                            .offset(x: 4, y: -4)
                    }
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Picture \(index + 1)")
                .accessibilityHint("Removes it")
            }
            Spacer(minLength: 0)
        }
        .photosPicker(isPresented: $choosingPhoto, selection: $picked, maxSelectionCount: max(Self.limit - images.count, 1), matching: .images)
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            picked = []
            Task {
                for item in items {
                    guard let data = try? await item.loadTransferable(type: Data.self) else { continue }
                    let name = item.itemIdentifier.map { String($0.prefix(8)) } ?? "photo"
                    if let attachment = ImageDownsizer.prepare(data, name: name), images.count < Self.limit {
                        images.append(attachment)
                    }
                }
            }
        }
        .fullScreenCover(isPresented: $takingPicture) {
            CameraPicker { data in
                if let data, let attachment = ImageDownsizer.prepare(data, name: "photo"), images.count < Self.limit {
                    images.append(attachment)
                }
                takingPicture = false
            }
            .ignoresSafeArea()
        }
    }
}

/// The system camera, handing back the shot as JPEG bytes, or `nil` when
/// the person cancels.
struct CameraPicker: UIViewControllerRepresentable {
    var onFinish: (Data?) -> Void

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = .camera
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ controller: UIImagePickerController, context: Context) {}

    func makeCoordinator() -> Coordinator {
        Coordinator(onFinish: onFinish)
    }

    final class Coordinator: NSObject, UIImagePickerControllerDelegate, UINavigationControllerDelegate {
        let onFinish: (Data?) -> Void

        init(onFinish: @escaping (Data?) -> Void) {
            self.onFinish = onFinish
        }

        func imagePickerController(_ picker: UIImagePickerController, didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]) {
            let image = info[.originalImage] as? UIImage
            onFinish(image?.jpegData(compressionQuality: 0.92))
        }

        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) {
            onFinish(nil)
        }
    }
}
