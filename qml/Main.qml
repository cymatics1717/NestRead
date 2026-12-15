import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

ApplicationWindow {
    id: root
    visible: true

    // Desktop: 80% of the available screen. Phones: the OS gives us the full
    // screen via desktopAvailable*, so this also works there.
    width: Math.round(Screen.desktopAvailableWidth * 0.8)
    height: Math.round(Screen.desktopAvailableHeight * 0.85)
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
