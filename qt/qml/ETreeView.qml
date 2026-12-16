import QtQuick
import QtQuick.Controls

TreeView {
    id: treeView

    property int fontPixelSize: 16
    property int rowMinHeight: 36
    property color foreground: "#222222"
    property color highlightColor: "#d6c540"
    property color altColor: "#eeeeee"

    signal itemSelected(display: string, path: string)
    signal itemHovered(display: string, path: string)

    alternatingRows: true
    selectionModel: ItemSelectionModel {
        id: selectModel
        model: treeView.model
    }

    delegate: Item {
        id: rowItem
        implicitWidth: treeView.width
        implicitHeight: Math.max(treeView.rowMinHeight, label.implicitHeight * 1.5)

        required property TreeView treeView
        required property bool isTreeNode
        required property bool expanded
        required property int hasChildren
        required property int depth
        required property int row
        required property int column
        required property bool current

        readonly property real indentation: 18
        readonly property real padding: 6
        readonly property bool showIndicator: isTreeNode && hasChildren > 0

        Rectangle {
            anchors.fill: parent
            border.width: 1
            border.color: "grey"
            color: rowItem.current ? treeView.highlightColor
                 : hoverHandler.hovered ? treeView.highlightColor
                 : (treeView.alternatingRows && rowItem.row % 2 !== 0)
                   ? treeView.altColor : Qt.lighter(treeView.altColor, 1.15)
        }

        HoverHandler {
            id: hoverHandler
            onHoveredChanged: {
                if (hovered) {
                    const idx = treeView.index(rowItem.row, 0);
                    treeView.itemHovered(idx.data(0) ?? "", idx.data(3) ?? "");
                }
            }
        }

        Label {
            id: indicator
            x: rowItem.padding + rowItem.depth * rowItem.indentation
            anchors.verticalCenter: parent.verticalCenter
            visible: rowItem.showIndicator
            text: "▶"
            font.pixelSize: treeView.fontPixelSize
            color: treeView.foreground
            rotation: rowItem.expanded ? 90 : 0
            Behavior on rotation {
                NumberAnimation { duration: 100 }
            }
        }

        Label {
            id: label
            x: rowItem.padding + rowItem.depth * rowItem.indentation
               + (rowItem.showIndicator ? rowItem.indentation : 0)
            anchors.verticalCenter: parent.verticalCenter
            width: Math.max(0, rowItem.width - x - rowItem.padding)
            text: model.display ?? ""
            font.pixelSize: treeView.fontPixelSize
            color: treeView.foreground
            elide: Text.ElideMiddle
            maximumLineCount: 1
        }

        // One tap handler for the whole row: the indicator zone only toggles
        // expansion, the rest selects the row and emits itemSelected().
        TapHandler {
            onTapped: (eventPoint) => {
                const idx = treeView.index(rowItem.row, 0);
                selectModel.setCurrentIndex(idx, ItemSelectionModel.NoUpdate);
                const onIndicator = rowItem.showIndicator
                    && eventPoint.position.x < rowItem.padding + (rowItem.depth + 1) * rowItem.indentation;
                if (onIndicator) {
                    treeView.toggleExpanded(rowItem.row);
                    return;
                }
                if (rowItem.hasChildren > 0)
                    treeView.toggleExpanded(rowItem.row);
                treeView.itemSelected(idx.data(0) ?? "", idx.data(3) ?? "");
            }
        }
    }
}
