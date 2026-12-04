# Manual device profiles

Open **Settings → Manual devices…**, choose a profile and a single device or receiver interface, then select **Test**. A successful test lets you save that selection. Normal automatic detection remains the default; choosing a profile does not enable that driver for the rest of the system.

- **Windows Bluetooth:** reads the selected Windows device node's battery property. The value can be cached or unavailable. It sends no HID feature reports.
- **MCHOSE:** explicitly tests the selected MCHOSE mouse receiver. A dedicated MCHOSE vendor ID can use the documented short status report without a product-name allowlist. Shared Realtek receivers still need a supported G3/A5 Ultra product identity, because the USB ID alone does not determine the firmware protocol. The app also checks the selected receiver, HID collection, report descriptor and response. An unrecognized receiver does not authorize exploratory reports.

MCHOSE testing and ongoing polling require separate confirmations. The live polling permission is limited to the tested handle and current app session. Reconnect or restart requires a new test; saved bindings are not permission to send reports. Another device with the same USB product ID does not hide a manually selected receiver. If automatic detection reports the same physical receiver, that reading is preferred.

This is not a universal battery reader: devices without a compatible, implemented protocol are still unsupported. A Windows device path or descriptor is not hardware authentication.
