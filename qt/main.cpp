#include <QBuffer>
#include <QFontDatabase>
#include <QGuiApplication>
#include <QImage>
#include <QNetworkAccessManager>
#include <QNetworkReply>
#include <QNetworkRequest>
#include <QQmlApplicationEngine>
#include <QStyleHints>
#include <QQmlContext>
#include <QQmlNetworkAccessManagerFactory>
#include <QTimer>

#if defined(Q_OS_ANDROID)
#include <QJniObject>
#include <qcoreapplication_platform.h>
#include <qnativeinterface.h>
#endif

#include "epubreader.hpp"

using namespace Qt::StringLiterals;

namespace {

// QQuickText loads <img> through the engine's network access manager
// (QQuickPixmap). Answer epub:// requests straight from the in-memory zip
// table so no extracted files are needed. A missing entry yields a 1x1
// transparent PNG success reply instead of a network error.
class MemoryReply final : public QNetworkReply
{
public:
    MemoryReply(const QUrl &url, const QByteArray &data, QObject *parent)
        : QNetworkReply(parent), m_data(data)
    {
        setUrl(url);
        setHeader(QNetworkRequest::ContentLengthHeader, data.size());
        setAttribute(QNetworkRequest::HttpStatusCodeAttribute, 200);
        open(OpenModeFlag::ReadOnly);
        QTimer::singleShot(0, this, [this]() {
            emit metaDataChanged();
            emit readyRead();
            emit finished();
        });
    }

    qint64 readData(char *data, qint64 maxSize) override
    {
        const qint64 n = qMin(maxSize, qint64(m_data.size() - m_pos));
        if (n <= 0)
            return 0;
        memcpy(data, m_data.constData() + m_pos, size_t(n));
        m_pos += n;
        return n;
    }

    bool isSequential() const override { return true; }

    void abort() override {}

private:
    QByteArray m_data;
    qint64 m_pos = 0;
};

class EpubAccessManager final : public QNetworkAccessManager
{
public:
    explicit EpubAccessManager(EpubReader *reader, QObject *parent)
        : QNetworkAccessManager(parent), m_reader(reader)
    {
    }

protected:
    QNetworkReply *createRequest(Operation op, const QNetworkRequest &request,
                                 QIODevice *outgoingData = nullptr) override
    {
        const QUrl url = request.url();
        if (url.scheme() == u"epub"_s && m_reader) {
            QByteArray data = m_reader->dataForUrl(url);
            // QQuickText also routes stylesheet <link> resources through the
            // pixmap loader, and a decode error there crashes Qt 6.12's
            // resourceRequestFinished() reentrantly. Never fail: anything
            // that is not a decodable image becomes a 1x1 transparent PNG.
            QImage probe;
            if (data.isEmpty() || !probe.loadFromData(data)) {
                QImage transparent(1, 1, QImage::Format_ARGB32);
                transparent.fill(Qt::transparent);
                QBuffer buffer(&data);
                transparent.save(&buffer, "PNG");
            }
            return new MemoryReply(url, data, this);
        }
        return QNetworkAccessManager::createRequest(op, request, outgoingData);
    }

private:
    EpubReader *m_reader;
};

class EpubNetworkFactory final : public QQmlNetworkAccessManagerFactory
{
public:
    explicit EpubNetworkFactory(EpubReader *reader) : m_reader(reader) {}
    QNetworkAccessManager *create(QObject *parent) override
    {
        return new EpubAccessManager(m_reader, parent);
    }

private:
    EpubReader *m_reader;
};

} // namespace

int main(int argc, char *argv[])
{
    qSetMessagePattern(
        "[%{time hh:mm:ss.zzz} "
        "%{if-debug}D%{endif}%{if-info}I%{endif}%{if-warning}W%{endif}"
        "%{if-critical}E%{endif}%{if-fatal}F%{endif}] "
        "%{if-debug}%{function}:%{line} %{endif}"
        "%{if-info}%{function}:%{line} %{endif}"
        "%{message}");

    QGuiApplication app(argc, argv);

#if defined(Q_OS_ANDROID)
    // Keep the Material controls and the system-bar icon appearance in the
    // light scheme the QML palette assumes (the in-app dark mode only
    // restyles the reading page, not the system bars). Setting the color
    // scheme also makes Qt apply the light-status-bar appearance hint, so
    // the status icons stay readable on the light strip above the header.
    if (auto *hints = QGuiApplication::styleHints())
        hints->setColorScheme(Qt::ColorScheme::Light);
#endif

#if defined(Q_OS_WASM)
    // Qt for WebAssembly exposes no system fonts to FreeType: the font
    // database contains only the bundled DejaVu faces (no CJK glyphs), so
    // every Chinese character rendered as tofu before. Register the CJK
    // fallback font shipped in fonts.qrc and append it to the application
    // font's family list (DejaVu metrics stay first for Latin text; the
    // slicer picks the same families up via QGuiApplication::font()).
    if (const int fontId = QFontDatabase::addApplicationFont(
            QStringLiteral(":/fonts/DroidSansFallbackFull.ttf"));
        fontId >= 0) {
        const QStringList families = QFontDatabase::applicationFontFamilies(fontId);
        if (!families.isEmpty()) {
            QFont appFont = QGuiApplication::font();
            QStringList wanted = appFont.families();
            for (const QString &family : families) {
                if (!wanted.contains(family))
                    wanted.append(family);
            }
            appFont.setFamilies(wanted);
            QGuiApplication::setFont(appFont);
        }
    }
#endif

    app.setOrganizationName(QStringLiteral("nestwhile"));
    app.setOrganizationDomain(QStringLiteral("https://www.nestwhile.com/"));
    app.setApplicationName(QStringLiteral("Epub Reader"));
    app.setApplicationVersion(QStringLiteral("0.2.0"));

    EpubReader reader;

    QQmlApplicationEngine engine;
    engine.setNetworkAccessManagerFactory(new EpubNetworkFactory(&reader));
    engine.rootContext()->setContextProperty(QStringLiteral("backEnd"), &reader);
    // Optional book passed on the command line: `appog path/to/book.epub`.
    // On Android the app is also registered for VIEW intents on EPUB files
    // (see android/AndroidManifest.xml); the activity's intent data is a
    // content:// URI for the picked document. QtActivity does not forward
    // onNewIntent to native code, so a VIEW intent delivered while the app
    // is already running is not picked up here -- cold starts are.
    QString initialBookPath = argc > 1 ? QString::fromLocal8Bit(argv[1]) : QString();
#if defined(Q_OS_ANDROID)
    {
        const QJniObject activity = QNativeInterface::QAndroidApplication::context();
        const QJniObject intent =
            activity.callObjectMethod("getIntent", "()Landroid/content/Intent;");
        if (intent.isValid()) {
            const QString action =
                intent.callObjectMethod("getAction", "()Ljava/lang/String;").toString();
            if (action == QStringLiteral("android.intent.action.VIEW")) {
                const QJniObject data =
                    intent.callObjectMethod("getData", "()Landroid/net/Uri;");
                if (data.isValid()) {
                    const QString uri =
                        data.callObjectMethod("toString", "()Ljava/lang/String;").toString();
                    if (!uri.isEmpty()) {
                        qInfo() << "opened from VIEW intent:" << uri;
                        initialBookPath = uri;
                    }
                }
            }
        }
    }
#endif
    engine.rootContext()->setContextProperty(QStringLiteral("initialBookPath"), initialBookPath);

    QObject::connect(&engine, &QQmlApplicationEngine::objectCreationFailed, &app,
                     []() { QCoreApplication::exit(-1); }, Qt::QueuedConnection);

    engine.load(QUrl(u"qrc:/qml/Main.qml"_s));
    if (engine.rootObjects().isEmpty())
        return -1;

    return app.exec();
}
