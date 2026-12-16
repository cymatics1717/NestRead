import QtQuick
import QtQuick.Controls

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

    background: Rectangle { color: "#f7f3ec" }

    StackView {
        id: stack
        anchors.fill: parent
        initialItem: "qrc:/qml/EPage.qml"
    }
}
