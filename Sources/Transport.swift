import Foundation

struct PublicationListener {
    private let workers: Int

    init() throws {
        workers = try LocalTransport.bind()
    }

    func serve(stopped: @escaping (String) -> Void, _ perform: @escaping (Request) throws -> Void) {
        let slots = DispatchSemaphore(value: workers)
        let requests = DispatchQueue(label: "kajo.transport.request", qos: .userInitiated, attributes: .concurrent)
        DispatchQueue(label: "kajo.transport", qos: .userInitiated).async {
            while true {
                slots.wait()
                do {
                    let publication = try autoreleasepool(invoking: LocalTransport.next)
                    requests.async {
                        defer { slots.signal() }
                        let message: String?
                        do {
                            try perform(publication.request)
                            message = nil
                        } catch {
                            message = error.localizedDescription
                        }
                        // A publisher may have timed out while the desktop was working.
                        try? LocalTransport.reply(publication.ticket, error: message)
                    }
                } catch {
                    slots.signal()
                    stopped(error.localizedDescription)
                    return
                }
            }
        }
    }
}
