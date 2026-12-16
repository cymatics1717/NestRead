import QtQuick
import QtQuick.Controls

// Flat chrome button used by the reader header/footer: no pill, a soft
// rounded hover fill and an accent tint while pressed.
Button {
    id: control
    property color fgColor: "#222222"
    property color accentColor: "#2f6b9a"
    property bool dense: false
    property int fontSize: 13

    flat: true
    padding: 8
    implicitHeight: dense ? 40 : 30

    background: Rectangle {
        radius: 6
        color: control.down
            ? Qt.rgba(control.accentColor.r, control.accentColor.g, control.accentColor.b, 0.20)
            : control.hovered
                ? Qt.rgba(control.accentColor.r, control.accentColor.g, control.accentColor.b, 0.10)
                : "transparent"
        Behavior on color { ColorAnimation { duration: 80 } }
    }

    contentItem: Label {
        text: control.text
        color: control.fgColor
        font.pixelSize: control.fontSize
        horizontalAlignment: Text.AlignHCenter
        verticalAlignment: Text.AlignVCenter
    }
}
