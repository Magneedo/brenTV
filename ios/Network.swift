// Requests, for threads of the core that wait for them; see brentv.h.

import Foundation

@_cdecl("ios_send")
func send(_ asked: UnsafePointer<br_request>, _ to: UnsafeMutableRawPointer) -> Int32 {
  let asked = asked.pointee
  guard let url = URL(string: String(cString: asked.url)) else { return Int32(NSURLErrorBadURL) }
  var request = URLRequest(url: url)
  request.timeoutInterval = asked.idle > 0 ? asked.idle : 3600
  for line in String(cString: asked.headers).split(separator: "\n") {
    guard let colon = line.firstIndex(of: ":") else { continue }
    let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
    request.setValue(value, forHTTPHeaderField: String(line[..<colon]))
  }
  if let body = asked.body {
    request.httpMethod = "PUT"
    request.httpBody = Data(bytes: body, count: asked.length)
  }
  guard asked.alone else { return Network.shared.send(request, asked, to) }
  let own = Network()
  defer { own.session.finishTasksAndInvalidate() }
  return own.send(request, asked, to)
}

private final class Network: NSObject, URLSessionDataDelegate {
  private final class Transfer {
    let to: UnsafeMutableRawPointer
    let done = DispatchSemaphore(value: 0)
    var error = 0

    init(to: UnsafeMutableRawPointer) { self.to = to }
  }

  static let shared = Network()
  private let lock = NSLock()
  private var transfers: [Int: Transfer] = [:]
  private(set) lazy var session: URLSession = {
    let about = URLSessionConfiguration.ephemeral
    about.urlCache = nil
    about.httpCookieAcceptPolicy = .never
    about.httpShouldSetCookies = false
    let queue = OperationQueue()
    queue.maxConcurrentOperationCount = 1
    return URLSession(configuration: about, delegate: self, delegateQueue: queue)
  }()

  func send(_ request: URLRequest, _ asked: br_request, _ to: UnsafeMutableRawPointer) -> Int32 {
    let transfer = Transfer(to: to)
    lock.lock()
    let task = session.dataTask(with: request)
    transfers[task.taskIdentifier] = transfer
    lock.unlock()
    task.resume()
    let end = asked.total > 0 ? DispatchTime.now() + asked.total : .distantFuture
    while transfer.done.wait(timeout: min(.now() + 0.1, end)) == .timedOut {
      let late = DispatchTime.now() >= end
      guard late || asked.stop?.pointee == true else { continue }
      task.cancel()
      transfer.done.wait()
      return Int32(late ? NSURLErrorTimedOut : NSURLErrorCancelled)
    }
    return Int32(transfer.error)
  }

  private func transfer(_ task: URLSessionTask) -> Transfer? {
    lock.lock()
    defer { lock.unlock() }
    return transfers[task.taskIdentifier]
  }

  func urlSession(
    _ session: URLSession, task: URLSessionTask,
    willPerformHTTPRedirection response: HTTPURLResponse, newRequest: URLRequest,
    completionHandler: @escaping (URLRequest?) -> Void
  ) {
    completionHandler(nil)
  }

  func urlSession(
    _ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
    completionHandler: @escaping (URLSession.ResponseDisposition) -> Void
  ) {
    guard let to = transfer(dataTask)?.to, let response = response as? HTTPURLResponse else {
      return completionHandler(.cancel)
    }
    let headers = response.allHeaderFields.map { "\($0): \($1)\n" }.joined()
    br_answer(to, Int32(response.statusCode), headers)
    completionHandler(.allow)
  }

  func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
    guard let to = transfer(dataTask)?.to, dataTask.state == .running else { return }
    let more = data.withUnsafeBytes {
      br_body(to, $0.bindMemory(to: UInt8.self).baseAddress, $0.count)
    }
    if !more { dataTask.cancel() }
  }

  func urlSession(
    _ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?
  ) {
    lock.lock()
    let transfer = transfers.removeValue(forKey: task.taskIdentifier)
    lock.unlock()
    transfer?.error = (error as NSError?)?.code ?? 0
    transfer?.done.signal()
  }
}
