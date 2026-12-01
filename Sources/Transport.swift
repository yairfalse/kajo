import Foundation

struct PublicationListener {
    private let workers: Int

    init() throws {
        workers = try LocalTransport.bind()
    }

    func serve(report: @escaping (String) -> Void, _ perform: @escaping (Request) throws -> Void) {
        let slots = DispatchSemaphore(value: workers)
        let requests = DispatchQueue(label: "kajo.transport.request", qos: .userInitiated, attributes: .concurrent)
        DispatchQueue(label: "kajo.transport", qos: .userInitiated).async {
            while true {
                slots.wait()
                do {
                    switch try autoreleasepool(invoking: LocalTransport.next) {
                    case let .stopped(reason):
                        slots.signal()
                        report(reason)
                        return
                    case let .publication(ticket, request):
                        requests.async {
                            defer { slots.signal() }
                            let message: String?
                            do {
                                let decoded = try request.get()
                                try perform(decoded)
                                message = nil
                            } catch {
                                message = error.localizedDescription
                            }
                            // A publisher may have timed out while the desktop was working.
                            try? LocalTransport.reply(ticket, error: message)
                        }
                    }
                } catch {
                    slots.signal()
                    report("Could not read a publication from Kajo core: \(error.localizedDescription)")
                    Thread.sleep(forTimeInterval: 0.1)
                }
            }
        }
    }
}
