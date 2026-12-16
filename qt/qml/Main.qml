import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

ApplicationWindow {
    id: root
    visible: true

    // Phones/tablets always get the full screen. Setting an 80% size here
    // is honored by Qt for Android (freeform window on Android 16), which
    // left a white margin at the right/bottom and shrank the logical width
    // so far that the compact toolbar overflowed off-screen.
    readonly property bool mobile: Qt.platform.os === "android" || Qt.platform.os === "ios"

    width: mobile ? Screen.width : Math.round(Screen.desktopAvailableWidth * 0.8)
    height: mobile ? Screen.height : Math.round(Screen.desktopAvailableHeight * 0.85)
    minimumWidth: 320
    minimumHeight: 240
    title: backEnd.bookTitle ? (backEnd.bookTitle + " — " + Application.name)
                              : Application.name

    background: Rectangle { color: "#e9e6e1" }

    StackView {
        id: stack
        anchors.fill: parent
        initialItem: "qrc:/qml/EPage.qml"
    }

    footer: ToolBar {
        // Keep the status bar clear of the gesture bar / home indicator
        // on edge-to-edge Android 15+ displays.
        bottomPadding: SafeArea.margins.bottom
        // Slimmer status strip on mobile (content is a single text row).
        height: mobile ? 32 + bottomPadding : implicitHeight
        RowLayout {
            anchors.fill: parent
            anchors.leftMargin: 8
            anchors.rightMargin: 8
            spacing: 10

            BusyIndicator {
                visible: backEnd.busy
                running: visible
                Layout.preferredHeight: 18
                Layout.preferredWidth: 18
            }
            Label {
                id: statusLabel
                text: backEnd.bookTitle || "就绪"
                elide: Text.ElideRight
                Layout.fillWidth: true
                TapHandler {
                    onTapped: {
                        if (backEnd.serverUrl)
                            Qt.openUrlExternally(backEnd.serverUrl);
                    }
                }
            }
            Label {
                id: clockLabel
                visible: root.width > 480
                text: Qt.formatDateTime(new Date(), "yyyy-MM-dd hh:mm")
            }
        }
    }

    // Minute precision is enough; a 1s timer only wasted battery on mobile.
    Timer {
        interval: 20000
        running: true
        repeat: true
        onTriggered: clockLabel.text = Qt.formatDateTime(new Date(), "yyyy-MM-dd hh:mm")
    }
}
