# Tailrace (iOS)

The iOS reader for Sluice. Built on a Mac with Xcode; the Xcode project is
generated from `project.yml` and not committed.

```sh
brew install xcodegen
cd ios
xcodegen
open Tailrace.xcodeproj
```

Then, once: select the Tailrace target > Signing & Capabilities > Team, and
pick your Personal Team (free Apple ID). Build to your phone. Free signing
expires after 7 days; build again from Xcode to renew.

Phase 0 contains one screen: enter the server address and check the
connection against `/healthz`.
