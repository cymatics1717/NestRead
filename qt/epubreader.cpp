#include "epubreader.hpp"
#include "legacycodec_tables.h"

#include <functional>
#include <memory>

#include <QDebug>
#include <QDir>
#include <QDomDocument>
#include <QFile>
#include <QFileInfo>
#include <QBuffer>
#include <QFont>
#include <QFutureWatcher>
#include <QGuiApplication>
#include <QHostAddress>
#include <QImage>
#include <QImageReader>
#include <QMimeDatabase>
#include <QRegularExpression>
#include <QCryptographicHash>
#include <QSet>
#include <QStandardPaths>
#include <QTextBlock>
#include <QTextCursor>
#include <QTextDocument>
#include <QTextDocumentFragment>
#include <QTextLayout>
#include <QTcpServer>
#include <QtConcurrent>
#if defined(Q_OS_ANDROID)
#include <QJniEnvironment>
#include <QJniObject>
#include <qcoreapplication_platform.h>
#include <qnativeinterface.h>
#endif
#include <QUrl>
#include <QUrlQuery>
#include <QtCore/private/qzipreader_p.h>

using namespace Qt::StringLiterals;

// ---------------------------------------------------------------------------
// Small file helpers (no exceptions, no whole-book buffers on the GUI thread)
// ---------------------------------------------------------------------------
namespace {

QByteArray readAllFile(const QString &path)
{
    QFile f(path);
    if (!f.open(QIODevice::ReadOnly))
        return {};
    return f.readAll();
}

QString localPath(const QString &input)
{
    if (input.startsWith(u"file:"_s))
        return QUrl(input).toLocalFile();
    return input;
}

#if defined(Q_OS_ANDROID)
// JNI fallback copy through ContentResolver.openInputStream. Qt's Android
// file engine only understands DocumentsProvider URIs; OEM file managers
// (e.g. ColorOS) hand out their own provider URIs in VIEW intents
// (content://com.coloros.filemanager/root/...), which QFile cannot open
// even though the grant is valid. Runs on a worker thread.
bool copyContentUriViaResolver(const QString &uri, const QString &tmpPath)
{
    QJniEnvironment jni;
    JNIEnv *env = jni.jniEnv();
    if (!env)
        return false;
    const auto takeException = [&]() {
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            return true;
        }
        return false;
    };

    QFile out(tmpPath);
    if (!out.open(QIODevice::WriteOnly))
        return false;
    bool ok = false;
    char data[64 * 1024];
    do {
        const jstring uriStr = env->NewStringUTF(uri.toUtf8().constData());
        jclass uriClass = env->FindClass("android/net/Uri");
        if (!uriStr || !uriClass || takeException())
            break;
        const jmethodID parse = env->GetStaticMethodID(
            uriClass, "parse", "(Ljava/lang/String;)Landroid/net/Uri;");
        jobject uriObj = parse ? env->CallStaticObjectMethod(uriClass, parse, uriStr) : nullptr;
        if (!uriObj || takeException())
            break;

        const QJniObject activity = QNativeInterface::QAndroidApplication::context();
        if (!activity.isValid())
            break;
        jclass ctxClass = env->GetObjectClass(activity.object());
        const jmethodID getResolver =
            ctxClass ? env->GetMethodID(ctxClass, "getContentResolver",
                                        "()Landroid/content/ContentResolver;")
                     : nullptr;
        jobject resolver =
            getResolver ? env->CallObjectMethod(activity.object(), getResolver) : nullptr;
        if (!resolver || takeException())
            break;
        jclass resolverClass = env->GetObjectClass(resolver);
        const jmethodID openInput =
            resolverClass ? env->GetMethodID(resolverClass, "openInputStream",
                                             "(Landroid/net/Uri;)Ljava/io/InputStream;")
                          : nullptr;
        jobject stream = openInput ? env->CallObjectMethod(resolver, openInput, uriObj) : nullptr;
        if (!stream || takeException())
            break;
        jclass streamClass = env->GetObjectClass(stream);
        const jmethodID read = streamClass ? env->GetMethodID(streamClass, "read", "([B)I") : nullptr;
        const jmethodID close =
            streamClass ? env->GetMethodID(streamClass, "close", "()V") : nullptr;
        jbyteArray buf = env->NewByteArray(jint(sizeof(data)));
        if (!read || !buf || takeException()) {
            if (close)
                env->CallVoidMethod(stream, close);
            takeException();
            break;
        }
        ok = true;
        while (ok) {
            const jint n = env->CallIntMethod(stream, read, buf);
            if (takeException()) {
                ok = false;
                break;
            }
            if (n < 0)
                break;
            if (n == 0)
                continue;
            env->GetByteArrayRegion(buf, 0, n, reinterpret_cast<jbyte *>(data));
            if (takeException() || out.write(data, n) != n) {
                ok = false;
                break;
            }
        }
        if (close)
            env->CallVoidMethod(stream, close);
        takeException();
    } while (false);

    out.close();
    if (!ok)
        QFile::remove(tmpPath);
    return ok;
}

// Copy a SAF content:// book into app-private storage and return the local
// path (empty on failure). Reading the content URI directly works through
// Qt's Android file engine, but every lazy zip entry reopens the provider
// stream, and concurrent opens from the parse/slice worker threads and the
// GUI thread can stall the UI. A local copy makes all later access plain
// file I/O, survives the SAF grant expiring, and is reused while the
// source size/mtime stay the same. Runs on a worker thread.
QString copyContentBookToCache(const QString &uri)
{
    const QFileInfo info(uri);
    const qint64 sourceSize = info.size();
    const QString cacheDir =
        QStandardPaths::writableLocation(QStandardPaths::AppDataLocation) + u"/books"_s;
    QDir().mkpath(cacheDir);

    const QString fingerprint =
        uri + u"|"_s + QString::number(sourceSize) + u"|"_s
        + info.lastModified().toString(Qt::ISODateWithMs);
    const QString hash = QString::fromLatin1(
        QCryptographicHash::hash(fingerprint.toUtf8(), QCryptographicHash::Sha1).toHex().left(12));
    QString base = info.fileName();
    if (base.isEmpty() || !base.endsWith(u".epub"_s, Qt::CaseInsensitive))
        base = u"book.epub"_s;
    for (QChar &ch : base) {
        if (!ch.isLetterOrNumber() && ch != u'.' && ch != u'-' && ch != u'_')
            ch = u'_';
    }
    const QString dest = cacheDir + u'/' + hash + u'-' + base;
    if (QFileInfo::exists(dest) && sourceSize > 0 && QFileInfo(dest).size() == sourceSize)
        return dest;

    const QString tmp = dest + u".tmp"_s;
    bool copied = false;
    {
        QFile in(uri);
        if (in.open(QIODevice::ReadOnly)) {
            QFile out(tmp);
            if (out.open(QIODevice::WriteOnly)) {
                copied = true;
                char buffer[64 * 1024];
                while (copied) {
                    const qint64 n = in.read(buffer, sizeof(buffer));
                    if (n < 0 || out.write(buffer, n) != n) {
                        copied = false;
                    } else if (n == 0) {
                        break;
                    }
                }
                out.close();
            }
            in.close();
        }
    }
    if (!copied)
        copied = copyContentUriViaResolver(uri, tmp);
    if (!copied) {
        QFile::remove(tmp);
        return {};
    }
    QFile::remove(dest);
    if (!QFile::rename(tmp, dest)) {
        QFile::remove(tmp);
        return {};
    }

    // Keep only the three most recently copied books so the cache cannot
    // grow without bound on the phone.
    const QFileInfoList copies = QDir(cacheDir)
                                     .entryInfoList({u"*.epub"_s}, QDir::Files, QDir::Time)
                                     .mid(0, 3);
    for (const QFileInfo &stale : QDir(cacheDir).entryInfoList({u"*.epub"_s}, QDir::Files))
        if (!copies.contains(stale))
            QFile::remove(stale.filePath());
    return dest;
}
#endif

// "a/./b/../c" -> "a/c"; leading "/" stripped. Empty result for "."/""
QString cleanRelPath(const QString &p)
{
    QString c = QDir::cleanPath(p);
    while (c.startsWith(u'/'))
        c.remove(0, 1);
    return c == u"."_s ? QString() : c;
}

// Two-byte legacy decoding via the generated grids in legacycodec_tables.h
// (GBK: leads 0x81-0xFE, trails 0x40-0xFE except 0x7F; Big5: leads
// 0xA1-0xF9, trails 0x40-0x7E then 0xA1-0xFE). trailIndex maps a trail byte
// to its column, or -1 when the byte cannot be a trail byte.
QString decodeTwoByteGrid(const QByteArray &data, const uint16_t *table, int leadMin,
                          int leadMax, int trailCount,
                          const std::function<int(unsigned char)> &trailIndex)
{
    QString out;
    out.reserve(data.size());
    for (qsizetype i = 0; i < data.size();) {
        const unsigned char b0 = static_cast<unsigned char>(data.at(i));
        if (b0 < 0x80) {
            out.append(QChar(b0));
            ++i;
            continue;
        }
        uint16_t cp = 0xFFFF;
        if (b0 >= leadMin && b0 <= leadMax && i + 1 < data.size()) {
            const int col = trailIndex(static_cast<unsigned char>(data.at(i + 1)));
            if (col >= 0)
                cp = table[(b0 - leadMin) * trailCount + col];
        }
        if (cp != 0xFFFF) {
            out.append(QChar(cp));
            i += 2;
        } else {
            out.append(QChar(0xFFFD));
            ++i; // resync at the next byte
        }
    }
    return out;
}

QString decodeWindows1252(const QByteArray &data)
{
    // 0x80-0x9F differ from Latin-1; 0xA0-0xFF are identity. Undefined
    // slots (0x81, 0x8D, 0x8F, 0x90, 0x9D) keep their C1 control code.
    static const uint16_t kHigh[32] = {
        0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021,
        0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x008D, 0x017D, 0x008F,
        0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
        0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
    };
    QString out;
    out.reserve(data.size());
    for (const char ch : data) {
        const unsigned char b = static_cast<unsigned char>(ch);
        out.append(QChar(b >= 0x80 && b < 0xA0 ? kHigh[b - 0x80] : uint16_t(b)));
    }
    return out;
}

// Decode a chapter's raw bytes. Most EPUBs are UTF-8, but many Chinese
// books ship GBK/Big5 XHTML; blindly assuming UTF-8 turns those into
// replacement-character garbage. The XML declaration / meta charset in
// the first kilobyte is ASCII-compatible in all of these encodings, so it
// can be sniffed before decoding. GBK/Big5 use the generated tables:
// QStringDecoder has no GB18030/Big5 converter without ICU, which the
// WebAssembly Qt builds do not ship. Shift-JIS/EUC-JP/EUC-KR chapters are
// not decoded yet and fall back to UTF-8.
QString decodeChapterText(const QByteArray &data)
{
    if (data.isEmpty())
        return {};
    if (data.startsWith("\xEF\xBB\xBF"))
        return QString::fromUtf8(data.constData() + 3, data.size() - 3);
    if (data.startsWith("\xFF\xFE") || data.startsWith("\xFE\xFF")) {
        // QString::fromUtf16 swaps on the BOM itself; skip it afterwards.
        QString s = QString::fromUtf16(reinterpret_cast<const char16_t *>(data.constData()),
                                       data.size() / 2);
        if (!s.isEmpty() && s.at(0) == QChar(0xFEFF))
            s.remove(0, 1);
        return s;
    }

    const QString head = QString::fromLatin1(data.left(1024)).toLower();
    static const QRegularExpression xmlDecl(R"(<\?xml[^>]*encoding\s*=\s*["']([^"']+)["'])");
    static const QRegularExpression metaCharset(R"(<meta[^>]+charset\s*=\s*["']?\s*([a-z0-9_\-]+))");
    static const QRegularExpression metaContentType(R"raw(<meta[^>]+content\s*=\s*["'][^"']*?charset=([a-z0-9_\-]+))raw");
    QString enc;
    if (const auto m = xmlDecl.match(head); m.hasMatch())
        enc = m.captured(1);
    else if (const auto m = metaCharset.match(head); m.hasMatch())
        enc = m.captured(1);
    else if (const auto m = metaContentType.match(head); m.hasMatch())
        enc = m.captured(1);

    if (enc.isEmpty() || enc == u"utf-8"_s || enc == u"utf8"_s)
        return QString::fromUtf8(data);

    if (enc == u"gbk"_s || enc == u"gb2312"_s || enc == u"gb_2312-80"_s
        || enc == u"gb18030"_s || enc == u"x-gbk"_s || enc == u"cp936"_s || enc == u"windows-936"_s) {
        // GB18030 four-byte sequences are not decoded (rare in books);
        // everything else is in the GBK grid. 0x80 is the euro sign here.
        return decodeTwoByteGrid(data, kGbkTable, kGbkLeadMin, 0xFE, kGbkTrailCount,
                                 [](unsigned char trail) {
                                     if (trail < 0x40 || trail == 0x7F || trail > 0xFE)
                                         return -1;
                                     return trail < 0x7F ? trail - 0x40 : trail - 0x41;
                                 });
    }
    if (enc == u"big5"_s || enc == u"big5-hkscs"_s || enc == u"big5eten"_s || enc == u"cp950"_s) {
        return decodeTwoByteGrid(data, kBig5Table, kBig5LeadMin, 0xF9, kBig5TrailCount,
                                 [](unsigned char trail) {
                                     if (trail >= 0x40 && trail <= 0x7E)
                                         return trail - 0x40;
                                     if (trail >= 0xA1 && trail <= 0xFE)
                                         return 0x3F + trail - 0xA1;
                                     return -1;
                                 });
    }
    if (enc == u"iso-8859-1"_s || enc == u"latin1"_s || enc == u"windows-1252"_s
        || enc == u"cp1252"_s || enc == u"iso8859-1"_s)
        return decodeWindows1252(data);

    return QString::fromUtf8(data);
}

// Basename without directory/extension, using plain string surgery only.
// Used for the in-memory (WebAssembly) source path, which must never be
// handed to QFileInfo on a worker thread (see startParse()).
QString baseNameNoExtension(const QString &path)
{
    QString name = path;
    const int slash = name.lastIndexOf(u'/');
    if (slash >= 0)
        name = name.mid(slash + 1);
    const int dot = name.lastIndexOf(u'.');
    if (dot > 0)
        name = name.left(dot);
    return name;
}

QPair<QString, QString> splitFragment(const QString &s)
{
    const int i = s.indexOf(u'#');
    if (i < 0)
        return {s, {}};
    return {s.left(i), QUrl::fromPercentEncoding(s.mid(i + 1).toUtf8())};
}

// Resolve an OPF/NCX/nav href against the directory of its containing file.
QString resolveRelPath(const QString &baseDirRel, const QString &href)
{
    const QString h = QUrl::fromPercentEncoding(href.toUtf8());
    if (h.startsWith(u'/'))
        return cleanRelPath(h);
    return cleanRelPath(baseDirRel.isEmpty() ? h : baseDirRel + u'/' + h);
}

QString withFragment(const QString &relPath, const QString &fragment)
{
    return fragment.isEmpty() ? relPath : relPath + u'#' + fragment;
}

QString collapsedText(const QDomElement &e)
{
    static const QRegularExpression ws(R"(\s+)");
    return e.text().replace(ws, u" "_s).trimmed();
}

bool localNameIs(const QDomNode &n, const QString &name)
{
    return n.localName() == name || n.nodeName() == name || n.nodeName().endsWith(u':' + name);
}

QList<QDomElement> childElements(const QDomNode &node)
{
    QList<QDomElement> out;
    for (QDomNode c = node.firstChild(); !c.isNull(); c = c.nextSibling()) {
        if (c.isElement())
            out.append(c.toElement());
    }
    return out;
}

QDomElement firstChild(const QDomNode &node, const QString &localName)
{
    for (const QDomElement &e : childElements(node)) {
        if (localNameIs(e, localName))
            return e;
    }
    return {};
}

QString attrValue(const QDomElement &e, const QString &localName)
{
    if (e.hasAttribute(localName))
        return e.attribute(localName);
    const QDomNamedNodeMap attrs = e.attributes();
    for (int i = 0; i < attrs.size(); ++i) {
        const QDomNode a = attrs.item(i);
        if (localNameIs(a, localName))
            return a.nodeValue();
    }
    return {};
}

QList<QDomElement> allElementsByLocalName(const QDomNode &root, const QString &localName)
{
    QList<QDomElement> out;
    QDomNode n = root.firstChild();
    // Iterative preorder walk (documents here are small).
    QList<QDomNode> stack;
    for (QDomNode c = root; !c.isNull();) {
        if (c.isElement() && localNameIs(c, localName))
            out.append(c.toElement());
        if (c.hasChildNodes()) {
            stack.append(c.nextSibling());
            c = c.firstChild();
        } else if (!c.nextSibling().isNull()) {
            c = c.nextSibling();
        } else {
            while (!stack.isEmpty()) {
                c = stack.takeLast();
                if (!c.isNull())
                    break;
            }
        }
    }
    (void)n;
    return out;
}

bool parseXmlBytes(const QByteArray &data, QDomDocument &doc)
{
    if (data.isEmpty())
        return false;
    // Decode first: QDom's byte-stream reader only honors UTF-8/UTF-16, so
    // GBK/Big5/... container.xml, OPF, nav and NCX files would garble.
    const QString text = decodeChapterText(data);
#if QT_VERSION >= QT_VERSION_CHECK(6, 8, 0)
    return static_cast<bool>(doc.setContent(text, QDomDocument::ParseOption::UseNamespaceProcessing));
#else
    return doc.setContent(text, true);
#endif
}

// Lazy zip access: nothing is extracted to disk. Each read opens the source
// zip and decompresses exactly one entry; `entries` maps the clean virtual
// path to the actual zip entry name. When `sourceData` is non-empty the zip
// is read from memory instead of by path: on WebAssembly the selected file
// is a weblocalfile: Blob that must not be reopened from worker threads
// (doing so aborts with "invalid handle" in the emval layer).
QByteArray zipReadEntry(const QString &sourcePath, const QByteArray &sourceData,
                        const QString &entryName)
{
    if (entryName.isEmpty())
        return {};
    if (!sourceData.isEmpty()) {
        QByteArray copy = sourceData; // QBuffer wants a mutable ref; never written
        QBuffer buffer(&copy);
        if (!buffer.open(QIODevice::ReadOnly))
            return {};
        QZipReader zip(&buffer);
        return zip.fileData(entryName);
    }
    if (sourcePath.isEmpty())
        return {};
    QZipReader zip(sourcePath);
    return zip.fileData(entryName);
}

QByteArray zipReadVirtual(const QString &sourcePath, const QByteArray &sourceData,
                          const QHash<QString, QString> &entries,
                          const QString &relPath)
{
    const auto it = entries.constFind(cleanRelPath(relPath));
    return it == entries.constEnd() ? QByteArray{}
                                    : zipReadEntry(sourcePath, sourceData, it.value());
}

QVariant imageFromVirtual(const QString &sourcePath, const QByteArray &sourceData,
                          const QHash<QString, QString> &entries,
                          const QUrl &url)
{
    if (url.scheme() != u"epub"_s)
        return {};
    const QByteArray bytes = zipReadVirtual(sourcePath, sourceData, entries, url.path());
    if (bytes.isEmpty())
        return {};
    QImage image;
    return image.loadFromData(bytes) ? QVariant(image) : QVariant{};
}

struct ManifestItem {
    QString href;
    QString properties;
    QString mediaType;
};

QList<EpubReader::TocEntry> parseNavEntries(const QDomElement &ol,
                                            const QString &navDirRel);
QList<EpubReader::TocEntry> parseNcxPoints(const QDomNode &parent,
                                           const QString &ncxDirRel);

QList<EpubReader::TocEntry> parseNavEntries(const QDomElement &ol, const QString &navDirRel)
{
    QList<EpubReader::TocEntry> out;
    for (const QDomElement &li : childElements(ol)) {
        if (!localNameIs(li, u"li"_s))
            continue;
        EpubReader::TocEntry entry;
        for (const QDomElement &child : childElements(li)) {
            if (localNameIs(child, u"a"_s) || localNameIs(child, u"link"_s)) {
                if (entry.title.isEmpty())
                    entry.title = collapsedText(child);
                const auto [path, frag] = splitFragment(attrValue(child, u"href"_s));
                if (!path.isEmpty())
                    entry.link = withFragment(resolveRelPath(navDirRel, path), frag);
            } else if (localNameIs(child, u"ol"_s)) {
                entry.children = parseNavEntries(child, navDirRel);
            }
        }
        if (!entry.title.isEmpty() || !entry.link.isEmpty() || !entry.children.isEmpty())
            out.append(std::move(entry));
    }
    return out;
}

QList<EpubReader::TocEntry> parseNcxPoints(const QDomNode &parent, const QString &ncxDirRel)
{
    QList<EpubReader::TocEntry> out;
    for (const QDomElement &np : childElements(parent)) {
        if (!localNameIs(np, u"navPoint"_s))
            continue;
        EpubReader::TocEntry entry;
        if (const QDomElement label = firstChild(np, u"navLabel"_s); !label.isNull())
            entry.title = collapsedText(label);
        if (const QDomElement content = firstChild(np, u"content"_s); !content.isNull()) {
            const auto [path, frag] = splitFragment(attrValue(content, u"src"_s));
            if (!path.isEmpty())
                entry.link = withFragment(resolveRelPath(ncxDirRel, path), frag);
        }
        entry.children = parseNcxPoints(np, ncxDirRel);
        if (!entry.title.isEmpty() || !entry.link.isEmpty() || !entry.children.isEmpty())
            out.append(std::move(entry));
    }
    return out;
}

QList<EpubReader::TocEntry> parseNavBytes(const QByteArray &data, const QString &navDirRel)
{
    QDomDocument doc;
    if (!parseXmlBytes(data, doc))
        return {};
    const QList<QDomElement> navs = allElementsByLocalName(doc, u"nav"_s);
    QDomElement chosen;
    for (const QDomElement &nav : navs) {
        const QString type = attrValue(nav, u"type"_s);
        if (type.split(u' ', Qt::SkipEmptyParts).contains(u"toc"_s)) {
            chosen = nav;
            break;
        }
    }
    if (chosen.isNull()) {
        for (const QDomElement &nav : navs) {
            if (!firstChild(nav, u"ol"_s).isNull()) {
                chosen = nav;
                break;
            }
        }
    }
    if (chosen.isNull() && !navs.isEmpty())
        chosen = navs.first();
    if (chosen.isNull())
        return {};
    if (const QDomElement ol = firstChild(chosen, u"ol"_s); !ol.isNull())
        return parseNavEntries(ol, navDirRel);
    const QList<QDomElement> ols = allElementsByLocalName(chosen, u"ol"_s);
    return ols.isEmpty() ? QList<EpubReader::TocEntry>{} : parseNavEntries(ols.first(), navDirRel);
}

QList<EpubReader::TocEntry> parseNcxBytes(const QByteArray &data, const QString &ncxDirRel)
{
    QDomDocument doc;
    if (!parseXmlBytes(data, doc))
        return {};
    const QList<QDomElement> maps = allElementsByLocalName(doc, u"navMap"_s);
    if (maps.isEmpty())
        return {};
    return parseNcxPoints(maps.first(), ncxDirRel);
}


// Builds the browser-preview TOC sidebar HTML. Runs on the parse thread:
// stub-page detection reads (and decompresses) spine entries, which used
// to hitch the GUI thread in applyBook() for large books.
QString buildTocSidebarHtmlForBook(
    const std::function<QByteArray(const QString &)> &readEntryFn,
    const QList<EpubReader::TocEntry> &toc,
    const QList<QString> &spines,
    const QHash<QString, int> &lookupIndex,
    const QList<EpubReader::RenditionInfo> &renditions,
    int currentRendition)
{
    if (toc.isEmpty())
        return {};

    // Some books split every chapter into a title-only stub page followed
    // by the real content page(s). Sidebar links should land on content.
    auto isStubPage = [&readEntryFn](const QString &rel) {
        const QByteArray data = readEntryFn(rel);
        if (data.isEmpty())
            return false;
        const QByteArray lower = data.left(qMin(data.size(), 64 * 1024)).toLower();
        if (lower.contains("<img"))
            return false; // image pages are content, however little text
        int from = lower.indexOf("<body");
        int to = lower.indexOf("</body");
        const QByteArray segment = (from >= 0 && to > from) ? data.mid(from, to - from) : data;
        static const QRegularExpression tagRe(QStringLiteral("<[^>]+>"));
        const QString text = decodeChapterText(segment).remove(tagRe).simplified();
        return text.size() <= 80;
    };
    auto resolveTocPath = [&](const QString &path) {
        const QString clean = cleanRelPath(path);
        const auto it = lookupIndex.constFind(clean);
        if (it == lookupIndex.constEnd())
            return clean;
        int idx = it.value();
        while (idx + 1 < spines.size() && isStubPage(spines.at(idx)))
            ++idx;
        return spines.at(idx);
    };

    auto encodePath = [](const QString &path) {
        QStringList segments = path.split(u'/');
        for (QString &seg : segments)
            seg = QString::fromUtf8(QUrl::toPercentEncoding(seg));
        return segments.join(u'/');
    };
    std::function<QString(const QList<EpubReader::TocEntry> &)> buildList =
        [&](const QList<EpubReader::TocEntry> &entries) {
            QString html = u"<ul>"_s;
            for (const auto &entry : entries) {
                const QString title = entry.title.toHtmlEscaped();
                const auto [path, frag] = splitFragment(entry.link);
                html += u"<li>"_s;
                if (path.isEmpty()) {
                    html += u"<span>"_s + title + u"</span>"_s;
                } else {
                    const QString resolved = resolveTocPath(path);
                    QString href = u"/"_s + encodePath(resolved);
                    if (!frag.isEmpty() && resolved == cleanRelPath(path))
                        href += u"#" + QString::fromUtf8(QUrl::toPercentEncoding(frag));
                    html += u"<a href=\""_s + href.toHtmlEscaped() + u"\">"_s + title + u"</a>"_s;
                }
                if (!entry.children.isEmpty())
                    html += buildList(entry.children);
                html += u"</li>"_s;
            }
            html += u"</ul>"_s;
            return html;
        };

    QString renditionsHtml;
    if (renditions.size() > 1) {
        renditionsHtml = u"<div class=\"og-renditions\">版本："_s;
        for (int i = 0; i < renditions.size(); ++i) {
            const QString title = renditions.at(i).title.toHtmlEscaped();
            renditionsHtml += (i == currentRendition)
                ? u"<strong>"_s + title + u"</strong> "_s
                : u"<a href=\"/__epub_rendition?i="_s + QString::number(i) + u"\">"_s + title + u"</a> "_s;
        }
        renditionsHtml += u"</div>"_s;
    }

    // Checkbox hack: no JavaScript needed, and every tag is XML-closed so
    // application/xhtml+xml pages stay well-formed.
    return u"<input type=\"checkbox\" id=\"og-toc-toggle\" class=\"og-toc-toggle\"/>"
           u"<label for=\"og-toc-toggle\" class=\"og-toc-button\">☰ 目录</label>"
           u"<aside class=\"og-toc-sidebar\">"_s
        + renditionsHtml + buildList(toc) + u"</aside>"_s;
}

EpubReader::ParsedBook parseBookFiles(const QString &sourcePath, const QByteArray &sourceData = {},
                                       const QString &overrideOpfRel = {})
{
    EpubReader::ParsedBook book;
    book.sourcePath = sourcePath;
    book.sourceData = sourceData;

    // Buffer must outlive zip (declared first, destroyed last).
    QByteArray bufferData = sourceData;
    QBuffer buffer(&bufferData);
    std::unique_ptr<QZipReader> zipHolder;
    QZipReader *zipPtr = nullptr;
    if (!sourceData.isEmpty()) {
        if (buffer.open(QIODevice::ReadOnly))
            zipPtr = new QZipReader(&buffer);
    } else {
        zipPtr = new QZipReader(sourcePath);
    }
    zipHolder.reset(zipPtr);
    QZipReader &zip = *zipHolder;
    if (!zipHolder || !zip.isReadable()) {
        book.error = u"无法打开 EPUB 文件（不是有效的 ZIP）: "_s + sourcePath;
        return book;
    }
    for (const auto &fi : zip.fileInfoList()) {
        if (fi.isSymLink)
            continue;
        const QString key = cleanRelPath(fi.filePath);
        if (!key.isEmpty())
            book.entries.insert(key, fi.filePath);
    }
    const auto entryBytes = [&zip, &book](const QString &rel) {
        const auto it = book.entries.constFind(cleanRelPath(rel));
        return it == book.entries.constEnd() ? QByteArray{} : zip.fileData(it.value());
    };

    QDomDocument containerDoc;
    if (!parseXmlBytes(entryBytes(u"META-INF/container.xml"_s), containerDoc)) {
        book.error = u"缺少 META-INF/container.xml"_s;
        return book;
    }
    // Multiple renditions: collect every rootfile package and read each
    // one's title; the selected rendition (default: first) is parsed in
    // full below, the others are kept for later switching.
    QList<QString> rootfilePaths;
    for (const QDomElement &rf : allElementsByLocalName(containerDoc, u"rootfile"_s)) {
        const QString p = cleanRelPath(attrValue(rf, u"full-path"_s));
        if (!p.isEmpty() && !rootfilePaths.contains(p))
            rootfilePaths << p;
    }
    if (rootfilePaths.isEmpty()) {
        book.error = u"container.xml 中没有 rootfile"_s;
        return book;
    }
    for (const QString &candidate : rootfilePaths) {
        EpubReader::RenditionInfo info;
        info.opfRel = candidate;
        QDomDocument candidateDoc;
        if (parseXmlBytes(entryBytes(candidate), candidateDoc)) {
            for (const QDomElement &section : childElements(candidateDoc.documentElement())) {
                if (!localNameIs(section, u"metadata"_s))
                    continue;
                for (const QDomElement &m : childElements(section)) {
                    if (info.title.isEmpty() && localNameIs(m, u"title"_s))
                        info.title = collapsedText(m);
                }
            }
        }
        if (info.title.isEmpty())
            info.title = QFileInfo(candidate).completeBaseName();
        book.renditions << info;
    }
    // Renditions often share one dc:title (e.g. print vs braille packages);
    // disambiguate duplicate titles with the package path.
    {
        QHash<QString, int> titleCounts;
        for (const auto &info : book.renditions)
            ++titleCounts[info.title];
        for (auto &info : book.renditions) {
            if (titleCounts.value(info.title) > 1) {
                QString stem = info.opfRel;
                if (stem.endsWith(u".opf"_s))
                    stem.chop(4);
                info.title += u" (" + stem + u")";
            }
        }
    }
    int selectedIdx = rootfilePaths.indexOf(cleanRelPath(overrideOpfRel));
    if (selectedIdx < 0)
        selectedIdx = 0;
    book.renditionIndex = selectedIdx;
    const QString opfRel = rootfilePaths.at(selectedIdx);

    QDomDocument opf;
    if (!parseXmlBytes(entryBytes(opfRel), opf)) {
        book.error = u"无法解析 OPF: "_s + opfRel;
        return book;
    }
    const QDomElement package = opf.documentElement();
    book.version = attrValue(package, u"version"_s);
    const QString opfDirRel = cleanRelPath(QFileInfo(opfRel).path());

    QHash<QString, ManifestItem> manifest;
    QString spineTocId;
    QList<QPair<QString, bool>> spineRefs; // idref, linear
    for (const QDomElement &section : childElements(package)) {
        if (localNameIs(section, u"metadata"_s)) {
            for (const QDomElement &m : childElements(section)) {
                if (book.title.isEmpty() && localNameIs(m, u"title"_s))
                    book.title = collapsedText(m);
            }
        } else if (localNameIs(section, u"manifest"_s)) {
            for (const QDomElement &item : childElements(section)) {
                if (!localNameIs(item, u"item"_s))
                    continue;
                const QString id = attrValue(item, u"id"_s);
                if (!id.isEmpty()) {
                    manifest.insert(id, {attrValue(item, u"href"_s),
                                          attrValue(item, u"properties"_s),
                                          attrValue(item, u"media-type"_s)});
                }
            }
        } else if (localNameIs(section, u"spine"_s)) {
            spineTocId = attrValue(section, u"toc"_s);
            for (const QDomElement &ref : childElements(section)) {
                if (!localNameIs(ref, u"itemref"_s))
                    continue;
                const QString idref = attrValue(ref, u"idref"_s);
                if (!idref.isEmpty()) {
                    spineRefs.append({idref, attrValue(ref, u"linear"_s) != u"no"_s});
                }
            }
        }
    }

    for (const auto &[idref, linear] : spineRefs) {
        Q_UNUSED(linear) // keep non-linear items reachable from the TOC, as before
        const auto it = manifest.constFind(idref);
        if (it == manifest.constEnd())
            continue;
        const auto [path, frag] = splitFragment(it->href);
        Q_UNUSED(frag)
        const QString rel = resolveRelPath(opfDirRel, path);
        if (!rel.isEmpty())
            book.spines.append(rel);
    }
    for (auto it = manifest.constBegin(); it != manifest.constEnd(); ++it) {
        if (it->mediaType == u"application/xhtml+xml"_s || it->mediaType == u"text/html"_s)
            book.htmlPaths.insert(resolveRelPath(opfDirRel, splitFragment(it->href).first));
    }
    if (book.spines.isEmpty()) {
        book.error = u"EPUB 书脊为空"_s;
        return book;
    }
    if (book.title.isEmpty())
        book.title = sourceData.isEmpty() ? QFileInfo(sourcePath).completeBaseName()
                                           : baseNameNoExtension(sourcePath);

    // EPUB 3: manifest item with properties="nav". EPUB 2: spine@toc -> NCX.
    QString navRel, ncxRel;
    for (auto it = manifest.constBegin(); it != manifest.constEnd(); ++it) {
        if (it->properties.split(u' ', Qt::SkipEmptyParts).contains(u"nav"_s)) {
            navRel = resolveRelPath(opfDirRel, splitFragment(it->href).first);
            break;
        }
    }
    if (!spineTocId.isEmpty() && manifest.contains(spineTocId))
        ncxRel = resolveRelPath(opfDirRel, splitFragment(manifest.value(spineTocId).href).first);

    if (!navRel.isEmpty()) {
        book.tocRelDir = cleanRelPath(QFileInfo(navRel).path());
        book.toc = parseNavBytes(entryBytes(navRel), book.tocRelDir);
    }
    if (book.toc.isEmpty() && !ncxRel.isEmpty()) {
        book.tocRelDir = cleanRelPath(QFileInfo(ncxRel).path());
        book.toc = parseNcxBytes(entryBytes(ncxRel), book.tocRelDir);
    }

    {
        QHash<QString, int> lookupIndex;
        for (int i = 0; i < book.spines.size(); ++i)
            lookupIndex.insert(book.spines.at(i), i);
        book.tocSidebarHtml = buildTocSidebarHtmlForBook(entryBytes, book.toc, book.spines,
                                                         lookupIndex, book.renditions,
                                                         book.renditionIndex);
    }

    book.ok = true;
    return book;
}

EpubReader::LibraryEntry scanFolderRecursive(const QString &path, int depth, int maxDepth)
{
    EpubReader::LibraryEntry entry;
    entry.name = QFileInfo(path).fileName();
    entry.path = path;
    entry.isDir = true;

    const QDir dir(path);
    const QList<QFileInfo> entries =
        dir.entryInfoList(QDir::NoDotAndDotDot | QDir::AllEntries, QDir::Name | QDir::IgnoreCase);
    QList<EpubReader::LibraryEntry> files;
    for (const QFileInfo &info : entries) {
        if (info.isFile() && info.suffix().compare(u"epub"_s, Qt::CaseInsensitive) == 0)
            files.append({info.fileName(), info.filePath(), false, {}});
    }
    entry.children = files;
    if (depth < maxDepth) {
        for (const QFileInfo &info : entries) {
            if (!info.isDir())
                continue;
            EpubReader::LibraryEntry sub = scanFolderRecursive(info.filePath(), depth + 1, maxDepth);
            if (!sub.children.isEmpty())
                entry.children.append(std::move(sub));
        }
    }
    return entry;
}

QStandardItem *makeTocItem(const EpubReader::TocEntry &entry)
{
    auto *item = new QStandardItem(entry.title);
    item->setData(entry.link, Qt::ToolTipRole);
    for (const auto &child : entry.children)
        item->appendRow(makeTocItem(child));
    return item;
}

// ---------------------------------------------------------------------------
// Chapter pagination: slice a long chapter into screen-height pages.
// Units are top-level block elements of the chapter body; each unit's height
// is measured with a throwaway QTextDocument at the real viewport width and
// font, then units are greedily packed into pages. Oversized units (long
// paragraphs, huge tables/lists) are split further by lines / rows / items.
// ---------------------------------------------------------------------------
struct SliceUnit {
    QString html;
    QString tag;
    QStringList anchors;
    QStringList parts; // <tr> rows for tables, <li> items for lists
};

// Everything the slicer needs to read entries from the in-memory zip table
// and resolve epub:// image URLs exactly like the in-app Text will.
struct SliceEntryCache {
    QMutex mutex;
    QHash<QString, QByteArray> data;
    QList<QString> order; // LRU, oldest first
    qsizetype bytes = 0;
    QHash<QString, QImage> images;
    QList<QString> imageOrder; // LRU, oldest first
    qsizetype imageBytes = 0;
};

struct SliceContext {
    QString sourcePath;
    QByteArray sourceData; // non-empty on WebAssembly: read zip from memory
    QHash<QString, QString> entries;
    QUrl baseUrl;          // epub:///chapter-dir/
    QString chapterDirRel; // virtual directory of the chapter ("" for root)
    QFont font;
    int pageW = 0;
    int pageH = 0;
    std::shared_ptr<SliceEntryCache> cache; // shared across this slice task
};

QByteArray zipReadVirtualCached(const SliceContext &ctx, const QString &relPath)
{
    const QString rel = cleanRelPath(relPath);
    if (!ctx.cache)
        return zipReadVirtual(ctx.sourcePath, ctx.sourceData, ctx.entries, rel);
    static constexpr qsizetype budget = 64 * 1024 * 1024;
    SliceEntryCache &cache = *ctx.cache;
    QMutexLocker locker(&cache.mutex);
    if (auto it = cache.data.find(rel); it != cache.data.end()) {
        cache.order.removeAll(rel);
        cache.order.append(rel);
        return it.value();
    }
    QByteArray data = zipReadVirtual(ctx.sourcePath, ctx.sourceData, ctx.entries, rel);
    if (data.size() > budget)
        return data;
    while (!cache.order.isEmpty() && cache.bytes + data.size() > budget) {
        const QString victim = cache.order.takeFirst();
        cache.bytes -= cache.data.value(victim).size();
        cache.data.remove(victim);
    }
    cache.data.insert(rel, data);
    cache.order.append(rel);
    cache.bytes += data.size();
    return data;
}

QImage sliceImage(const SliceContext &ctx, const QString &relPath)
{
    const QString rel = cleanRelPath(relPath);
    if (!ctx.cache)
        return {};
    static constexpr qsizetype budget = 64 * 1024 * 1024;
    SliceEntryCache &cache = *ctx.cache;
    {
        QMutexLocker locker(&cache.mutex);
        if (auto it = cache.images.find(rel); it != cache.images.end()) {
            cache.imageOrder.removeAll(rel);
            cache.imageOrder.append(rel);
            return it.value();
        }
    }
    const QByteArray bytes = zipReadVirtualCached(ctx, rel);
    QImage image;
    if (bytes.isEmpty() || !image.loadFromData(bytes))
        return {};
    {
        QMutexLocker locker(&cache.mutex);
        while (!cache.imageOrder.isEmpty() && cache.imageBytes + image.sizeInBytes() > budget) {
            const QString victim = cache.imageOrder.takeFirst();
            cache.imageBytes -= cache.images.value(victim).sizeInBytes();
            cache.images.remove(victim);
        }
        if (!cache.images.contains(rel)) {
            cache.images.insert(rel, image);
            cache.imageOrder.append(rel);
            cache.imageBytes += image.sizeInBytes();
        }
    }
    return image;
}

QTextDocument::ResourceProvider sliceProvider(const SliceContext &ctx)
{
    // ctx outlives every measurement document created with this provider.
    return [&ctx](const QUrl &url) -> QVariant {
        if (url.scheme() != u"epub"_s)
            return {};
        const QImage image = sliceImage(ctx, url.path());
        return image.isNull() ? QVariant{} : QVariant(image);
    };
}

qreal measureHtmlHeight(const QString &html, const SliceContext &ctx)
{
    QTextDocument doc;
    doc.setDefaultFont(ctx.font);
    doc.setBaseUrl(ctx.baseUrl);
    doc.setResourceProvider(sliceProvider(ctx));
    doc.setTextWidth(ctx.pageW);
    doc.setHtml(html);
    return doc.size().height();
}

QString serializeDomNode(const QDomNode &node)
{
    QDomDocument tmp;
    tmp.appendChild(tmp.importNode(node, true));
    QString s = QString::fromUtf8(tmp.toByteArray().trimmed());
    if (s.startsWith(u"<?xml"_s)) {
        const int end = s.indexOf(u"?>"_s);
        if (end >= 0)
            s = s.mid(end + 2).trimmed();
    }
    return s;
}

QString domLocalTag(const QDomElement &e)
{
    QString name = e.tagName();
    const int colon = name.indexOf(u':');
    if (colon >= 0)
        name = name.mid(colon + 1);
    return name.toLower();
}

void collectAnchorsDom(const QDomNode &node, QStringList &out)
{
    if (node.isElement()) {
        const QDomElement e = node.toElement();
        for (const char *attr : {"id", "name"}) {
            const QString value = e.attribute(QLatin1String(attr)).trimmed();
            if (!value.isEmpty() && !out.contains(value))
                out << value;
            const QString decoded = QUrl::fromPercentEncoding(value.toUtf8());
            if (!decoded.isEmpty() && decoded != value && !out.contains(decoded))
                out << decoded;
        }
    }
    for (QDomNode c = node.firstChild(); !c.isNull(); c = c.nextSibling())
        collectAnchorsDom(c, out);
}

void collectSliceUnits(const QDomNode &node, QList<SliceUnit> &out)
{
    static const QSet<QString> containers = {u"div"_s, u"section"_s, u"article"_s, u"header"_s,
                                             u"footer"_s, u"main"_s, u"nav"_s, u"figure"_s,
                                             u"aside"_s, u"html"_s, u"body"_s};
    static const QSet<QString> skipped = {u"script"_s, u"style"_s, u"head"_s, u"title"_s,
                                          u"meta"_s, u"link"_s};
    static const QSet<QString> blocks = {u"p"_s, u"h1"_s, u"h2"_s, u"h3"_s, u"h4"_s, u"h5"_s,
                                         u"h6"_s, u"ul"_s, u"ol"_s, u"dl"_s, u"li"_s, u"blockquote"_s,
                                         u"pre"_s, u"table"_s, u"img"_s, u"hr"_s, u"address"_s,
                                         u"center"_s, u"figcaption"_s, u"dt"_s, u"dd"_s};

    // Anchors on the container element itself (e.g. <aside id="footnote-1">)
    // belong to its first child unit; descendants carry their own.
    auto ownAnchors = [](const QDomElement &e) {
        QStringList anchors;
        for (const char *attr : {"id", "name"}) {
            const QString value = e.attribute(QLatin1String(attr)).trimmed();
            if (!value.isEmpty() && !anchors.contains(value))
                anchors << value;
            const QString decoded = QUrl::fromPercentEncoding(value.toUtf8());
            if (!decoded.isEmpty() && decoded != value && !anchors.contains(decoded))
                anchors << decoded;
        }
        return anchors;
    };

    QString inlineHtml;
    QList<QDomNode> inlineNodes;
    auto flushInline = [&]() {
        if (!inlineHtml.trimmed().isEmpty()) {
            SliceUnit unit{inlineHtml, u"__inline"_s, {}, {}};
            for (const QDomNode &n : inlineNodes)
                collectAnchorsDom(n, unit.anchors);
            out.append(std::move(unit));
        }
        inlineHtml.clear();
        inlineNodes.clear();
    };

    for (QDomNode child = node.firstChild(); !child.isNull(); child = child.nextSibling()) {
        if (child.nodeType() == QDomNode::TextNode || child.nodeType() == QDomNode::CDATASectionNode) {
            inlineHtml += child.nodeValue().toHtmlEscaped();
            inlineNodes.append(child);
            continue;
        }
        if (!child.isElement())
            continue;
        const QDomElement elem = child.toElement();
        const QString tag = domLocalTag(elem);
        if (skipped.contains(tag))
            continue;
        if (containers.contains(tag)) {
            flushInline();
            const int before = out.size();
            collectSliceUnits(elem, out);
            const QStringList own = ownAnchors(elem);
            if (!own.isEmpty()) {
                if (out.size() > before) {
                    for (const QString &a : own) {
                        if (!out[before].anchors.contains(a))
                            out[before].anchors << a;
                    }
                } else {
                    out.append({serializeDomNode(elem), tag, own, {}});
                }
            }
        } else if (blocks.contains(tag)) {
            flushInline();
            SliceUnit unit;
            unit.html = serializeDomNode(elem);
            unit.tag = tag;
            collectAnchorsDom(elem, unit.anchors);
            if (tag == u"table"_s) {
                const QDomNodeList rows = elem.elementsByTagName(u"tr"_s);
                for (int i = 0; i < rows.size(); ++i)
                    unit.parts << serializeDomNode(rows.at(i));
            } else if (tag == u"ul"_s || tag == u"ol"_s || tag == u"dl"_s) {
                for (const QDomElement &c : childElements(elem)) {
                    const QString ct = domLocalTag(c);
                    if (ct == u"li"_s || ct == u"dt"_s || ct == u"dd"_s)
                        unit.parts << serializeDomNode(c);
                }
            }
            out.append(std::move(unit));
        } else {
            inlineHtml += serializeDomNode(elem);
            inlineNodes.append(child);
        }
    }
    flushInline();
}

// Downscale images that exceed the page so a page never overflows vertically.
QString fitImagesToPage(const QString &html, const SliceContext &ctx)
{
    if (ctx.pageW <= 0 || ctx.pageH <= 0)
        return html;
    static const QRegularExpression imgRe(QStringLiteral("<img\\b[^>]*>"), QRegularExpression::CaseInsensitiveOption);
    static const QRegularExpression srcRe(QStringLiteral("src\\s*=\\s*[\"']([^\"']+)[\"']"),
                                          QRegularExpression::CaseInsensitiveOption);
    static const QRegularExpression sizeAttrRe(QStringLiteral("\\s(?:width|height)\\s*=\\s*(?:\"[^\"]*\"|'[^']*'|[^\\s>]+)"),
                                               QRegularExpression::CaseInsensitiveOption);
    QString result;
    int last = 0;
    auto it = imgRe.globalMatch(html);
    while (it.hasNext()) {
        const QRegularExpressionMatch m = it.next();
        result += html.mid(last, m.capturedStart() - last);
        QString tag = m.captured();
        last = m.capturedEnd();

        const QRegularExpressionMatch sm = srcRe.match(tag);
        if (!sm.hasMatch()) {
            result += tag;
            continue;
        }
        const QString src = sm.captured(1);
        if (src.startsWith(u"data:"_s) || src.startsWith(u"http"_s)) {
            result += tag;
            continue;
        }
        QString relPath;
        if (src.startsWith(u"epub:"_s)) {
            relPath = cleanRelPath(QUrl(src).path());
        } else {
            const QString rel = QUrl::fromPercentEncoding(splitFragment(src).first.toUtf8());
            relPath = rel.startsWith(u'/') ? cleanRelPath(rel)
                                           : cleanRelPath(ctx.chapterDirRel + u'/' + rel);
        }
        QByteArray bytes = zipReadVirtualCached(ctx, relPath);
        QBuffer buffer(&bytes);
        const QSize size = QImageReader(&buffer).size();
        if (!size.isValid() || size.isEmpty()) {
            result += tag;
            continue;
        }
        const qreal scale = qMin(qMin(1.0, qreal(ctx.pageW) / size.width()), qreal(ctx.pageH) / size.height());
        if (scale >= 0.999) {
            result += tag;
            continue;
        }
        const qreal fit = scale * 0.98;
        tag.remove(sizeAttrRe);
        const QString attrs = u" width=\""_s + QString::number(int(size.width() * fit))
            + u"\" height=\""_s + QString::number(int(size.height() * fit)) + u"\"";
        const int insertAt = tag.endsWith(u"/>"_s) ? tag.size() - 2 : tag.size() - 1;
        tag.insert(insertAt, attrs);
        result += tag;
    }
    result += html.mid(last);
    return result;
}

// Split one HTML fragment by text lines, measuring candidate ranges with
// real QTextDocument fragments so page heights stay accurate.
QStringList splitHtmlByLines(const QString &html, const SliceContext &ctx, int limit)
{
    QTextDocument doc;
    doc.setDefaultFont(ctx.font);
    doc.setBaseUrl(ctx.baseUrl);
    doc.setResourceProvider(sliceProvider(ctx));
    doc.setTextWidth(ctx.pageW);
    doc.setHtml(html);
    if (doc.size().height() <= limit || doc.blockCount() == 0)
        return {html};

    QList<QPair<int, int>> lines;
    lines.reserve(64);
    for (QTextBlock b = doc.begin(); b.isValid(); b = b.next()) {
        QTextLayout *layout = b.layout();
        for (int i = 0; i < layout->lineCount(); ++i) {
            const QTextLine line = layout->lineAt(i);
            const int start = b.position() + line.textStart();
            const int end = (i + 1 < layout->lineCount())
                ? b.position() + layout->lineAt(i + 1).textStart()
                : qMin(b.position() + b.length(), doc.characterCount() - 1);
            lines.append({start, end});
        }
    }
    if (lines.isEmpty())
        return {html};

    auto rangeFragment = [&](int a, int b) {
        // QTextCursor positions must stay within [0, characterCount() - 1];
        // block position+length of the last block equals characterCount().
        const int maxPos = qMax(0, doc.characterCount() - 1);
        QTextCursor cur(&doc);
        cur.setPosition(qBound(0, a, maxPos));
        cur.setPosition(qBound(0, b, maxPos), QTextCursor::KeepAnchor);
        return cur.selection();
    };
    auto rangeHeight = [&](int a, int b) {
        QTextDocument tmp;
        tmp.setDefaultFont(ctx.font);
        tmp.setBaseUrl(ctx.baseUrl);
        tmp.setResourceProvider(sliceProvider(ctx));
        tmp.setTextWidth(ctx.pageW);
        QTextCursor tc(&tmp);
        tc.insertFragment(rangeFragment(a, b));
        return tmp.size().height();
    };
    static const QRegularExpression tagRe(QStringLiteral("<[^>]+>"));
    auto hasContent = [&](QString frag) {
        return frag.contains(u"<img"_s) || !frag.remove(tagRe).trimmed().isEmpty();
    };
    QStringList out;
    int curStart = -1;
    for (const auto &[s, e] : lines) {
        if (curStart < 0) {
            curStart = s;
            if (rangeHeight(s, e) > limit) {
                const QString frag = rangeFragment(s, e).toHtml();
                if (hasContent(frag))
                    out << frag;
                curStart = -1;
            }
            continue;
        }
        if (rangeHeight(curStart, e) <= limit)
            continue;
        const QString frag = rangeFragment(curStart, s).toHtml();
        if (hasContent(frag))
            out << frag;
        curStart = s;
        if (rangeHeight(s, e) > limit) {
            const QString single = rangeFragment(s, e).toHtml();
            if (hasContent(single))
                out << single;
            curStart = -1;
        }
    }
    if (curStart >= 0) {
        const QString frag = rangeFragment(curStart, lines.last().second).toHtml();
        if (hasContent(frag))
            out << frag;
    }
    return out.isEmpty() ? QStringList{html} : out;
}

QStringList splitWrappedParts(const QString &tag, const QStringList &parts, const SliceContext &ctx,
                              int limit)
{
    QStringList out;
    const auto wrapped = [&tag](const QString &inner) { return u'<' + tag + u'>' + inner + u"</" + tag + u'>'; };
    QString cur;
    for (const QString &part : parts) {
        if (!cur.isEmpty() && measureHtmlHeight(wrapped(cur + part), ctx) > limit) {
            out << wrapped(cur);
            cur.clear();
        }
        if (measureHtmlHeight(wrapped(part), ctx) > limit) {
            for (const QString &sub : splitHtmlByLines(wrapped(part), ctx, limit))
                out << sub;
        } else {
            cur += part;
        }
    }
    if (!cur.isEmpty())
        out << wrapped(cur);
    return out;
}

QStringList splitOversizedUnit(const SliceUnit &unit, const SliceContext &ctx, int limit)
{
    if (unit.tag == u"table"_s && !unit.parts.isEmpty())
        return splitWrappedParts(u"table"_s, unit.parts, ctx, limit);
    if ((unit.tag == u"ul"_s || unit.tag == u"ol"_s || unit.tag == u"dl"_s) && !unit.parts.isEmpty())
        return splitWrappedParts(unit.tag, unit.parts, ctx, limit);
    if (unit.tag == u"img"_s)
        return {unit.html}; // fitImagesToPage() scales it into the page later
    return splitHtmlByLines(unit.html, ctx, limit);
}

EpubReader::SliceResult sliceChapterPages(const QByteArray &htmlBytes, const SliceContext &ctx)
{
    const int pageW = ctx.pageW;
    const int pageH = ctx.pageH;
    EpubReader::SliceResult result;
    const QString whole = decodeChapterText(htmlBytes);
    if (pageW <= 0 || pageH <= 0) {
        result.pages = {whole};
        return result;
    }
    const int limit = qMax(10, pageH - 2);
    const auto fallback = [&]() {
        for (const QString &p : splitHtmlByLines(whole, ctx, limit))
            result.pages << fitImagesToPage(p, ctx);
        if (result.pages.isEmpty())
            result.pages = {whole};
    };

    QDomDocument dom;
    bool ok = false;
    // Parse the decoded text, not the raw bytes: the byte-stream reader
    // ignores legacy encodings (GBK/Big5/Shift-JIS chapters garbled).
    const QString chapterText = decodeChapterText(htmlBytes);
#if QT_VERSION >= QT_VERSION_CHECK(6, 8, 0)
    ok = static_cast<bool>(dom.setContent(chapterText, QDomDocument::ParseOption::Default));
#else
    ok = dom.setContent(chapterText);
#endif
    QDomElement body;
    if (ok) {
        const QDomNodeList bodies = dom.elementsByTagName(u"body"_s);
        if (!bodies.isEmpty())
            body = bodies.at(0).toElement();
    }
    if (!ok || body.isNull()) {
        fallback();
        return result;
    }

    QList<SliceUnit> units;
    collectSliceUnits(body, units);
    if (units.isEmpty()) {
        fallback();
        return result;
    }

    QList<qreal> heights;
    heights.reserve(units.size());
    for (const SliceUnit &u : units)
        heights << measureHtmlHeight(u.html, ctx);

    QStringList pages;
    QList<QList<int>> pageUnits;
    QList<int> curUnits;
    QString curHtml;
    qreal curH = 0;
    auto emitPage = [&](const QString &html, const QList<int> &idxs) {
        pages << html;
        pageUnits << idxs;
    };

    for (int i = 0; i < units.size(); ++i) {
        const qreal uh = heights.at(i);
        if (uh > limit) {
            if (!curUnits.isEmpty()) {
                emitPage(curHtml, curUnits);
                curUnits.clear();
                curHtml.clear();
                curH = 0;
            }
            for (const QString &sub : splitOversizedUnit(units.at(i), ctx, limit))
                emitPage(sub, {i});
            continue;
        }
        if (!curUnits.isEmpty() && curH + uh > limit) {
            emitPage(curHtml, curUnits);
            curUnits.clear();
            curHtml.clear();
            curH = 0;
        }
        curUnits << i;
        curHtml += units.at(i).html;
        curH += uh;
    }
    if (!curUnits.isEmpty())
        emitPage(curHtml, curUnits);

    // Repair: summed per-unit heights can drift from the measured height of
    // the combined page (margin rounding). Verify each page as rendered and
    // move its last unit to a following page until it fits.
    auto unitsHtml = [&units](const QList<int> &idxs) {
        QString s;
        for (int ui : idxs)
            s += units.at(ui).html;
        return s;
    };
    for (int i = 0; i < pages.size(); ++i) {
        pages[i] = fitImagesToPage(pages.at(i), ctx);
        while (pageUnits.at(i).size() > 1
               && measureHtmlHeight(pages.at(i), ctx) > limit) {
            const int moved = pageUnits[i].takeLast();
            pages[i] = fitImagesToPage(unitsHtml(pageUnits.at(i)), ctx);
            pages.insert(i + 1, fitImagesToPage(units.at(moved).html, ctx));
            pageUnits.insert(i + 1, QList<int>{moved});
        }
        // Single-unit page (e.g. a tall cover image whose line box strut
        // adds height beyond the image itself): shrink images by the
        // measured overflow until the page fits.
        if (pageUnits.at(i).size() == 1) {
            int budget = limit;
            for (int iter = 0; iter < 5; ++iter) {
                const qreal h = measureHtmlHeight(pages.at(i), ctx);
                if (h <= limit)
                    break;
                budget -= int(h - limit) + 2;
                if (budget < 10)
                    break;
                SliceContext fitCtx = ctx;
                fitCtx.pageH = budget;
                pages[i] = fitImagesToPage(pages.at(i), fitCtx);
            }
        }
    }
    for (int p = 0; p < pages.size(); ++p) {
        for (int ui : pageUnits.at(p)) {
            for (const QString &a : units.at(ui).anchors) {
                if (!result.anchors.contains(a))
                    result.anchors.insert(a, p);
            }
        }
    }

    result.pages = pages.isEmpty() ? QStringList{whole} : pages;
    return result;
}

QString encodeUrlPath(const QString &path)
{
    QStringList segments = path.split(u'/');
    for (QString &seg : segments)
        seg = QString::fromUtf8(QUrl::toPercentEncoding(seg));
    return segments.join(u'/');
}

// Polls the applied-book counter and reloads at "/" when the app opens a
// different book. The seed is the counter value when the page was served,
// so a switch completing before the first poll is still detected.
// Contains no '<' or '&' so it is safe in any served page.
QByteArray pollScript(const QString &seedVersion)
{
    const QByteArray seed = seedVersion.isEmpty() ? QByteArrayLiteral("null")
                                                  : "'" + seedVersion.toUtf8() + "'";
    return "<script>(function(){var v=" + seed
        + ";setInterval(function(){"
          "fetch('/__epub_version',{cache:'no-store'}).then(function(r){return r.text();})"
          ".then(function(t){if(v===null){v=t;}else if(t!==v){location.replace('/');}})"
          ".catch(function(){});},1000);})();</script>";
}

// Font-size panel logic: scales the root font size (em-based epub styles
// follow) and persists per-origin in localStorage.
QByteArray fontScript()
{
    return QByteArrayLiteral(
        "<script>(function(){var KEY='og-font-scale';"
        "function current(){var s=parseFloat(localStorage.getItem(KEY)||'100');"
        "if(!isFinite(s))s=100;return Math.max(50,Math.min(200,s));}"
        "function apply(){var s=current();document.documentElement.style.fontSize=s+'%';"
        "var v=document.querySelector('.og-font-value');if(v)v.textContent=Math.round(s)+'%';}"
        "function setScale(s){s=Math.max(50,Math.min(200,s));localStorage.setItem(KEY,String(s));apply();}"
        "function delta(d){setScale(current()+d);}"
        "function wire(){apply();"
        "var b=document.getElementById('og-font-button');"
        "if(b)b.addEventListener('click',function(){document.documentElement.classList.toggle('og-font-open');});"
        "var dec=document.querySelector('.og-font-dec');"
        "if(dec)dec.addEventListener('click',function(){delta(-10);});"
        "var inc=document.querySelector('.og-font-inc');"
        "if(inc)inc.addEventListener('click',function(){delta(10);});"
        "var rst=document.querySelector('.og-font-reset');"
        "if(rst)rst.addEventListener('click',function(){setScale(100);});}"
        "if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',wire);else wire();"
        "})();</script>");
}

bool looksLikeHtml(const QByteArray &data)
{
    // EPUB content documents are full XHTML documents even when their zip
    // entries carry no .xhtml extension (seen in the wild).
    const int n = qMin(data.size(), 2048);
    return data.left(n).toLower().contains("<html");
}

QByteArray sniffedMime(const QByteArray &data)
{
    if (data.size() >= 3 && (unsigned char)data.at(0) == 0xFF && (unsigned char)data.at(1) == 0xD8
        && (unsigned char)data.at(2) == 0xFF)
        return "image/jpeg";
    if (data.size() >= 4 && data.startsWith("\x89PNG"))
        return "image/png";
    if (data.startsWith("GIF87a") || data.startsWith("GIF89a"))
        return "image/gif";
    if (data.size() >= 12 && data.startsWith("RIFF") && data.mid(8, 4) == "WEBP")
        return "image/webp";
    return {};
}

} // namespace

// The single live reader serving epub:// image requests (see ctor).
static EpubReader *s_activeReader = nullptr;
static bool s_resourceProviderInstalled = false;

// ---------------------------------------------------------------------------
// EpubReader
// ---------------------------------------------------------------------------
EpubReader::EpubReader(QObject *parent)
    : QObject(parent)
    , m_tocModel(new QStandardItemModel(this))
    , m_epubModel(new QStandardItemModel(this))
{
    s_activeReader = this;
    if (!s_resourceProviderInstalled) {
        s_resourceProviderInstalled = true;
        const auto original = QTextDocument::defaultResourceProvider();
        QTextDocument::setDefaultResourceProvider(
            [original](const QUrl &url) -> QVariant {
                if (url.scheme() == u"epub"_s && s_activeReader)
                    return s_activeReader->imageResource(url);
                return original ? original(url) : QVariant{};
            });
    }
    m_tocModel->setHorizontalHeaderLabels({u"目录"_s});
    m_epubModel->setHorizontalHeaderLabels({u"书库"_s});

#if defined(Q_OS_WASM)
    // A browser page cannot listen on a TCP/WebSocket port, so the local
    // preview server does not exist on this platform. m_serverUrl stays
    // empty and the status bar simply shows no URL. (Attempting to listen
    // anyway only produced "WebSocket servers are not supported" warnings.)
    qInfo() << "local EPUB preview server is not available on WebAssembly";
#else
    m_httpServer = std::make_unique<QHttpServer>(this);
    auto *tcp = new QTcpServer(this);
    if (tcp->listen(QHostAddress::LocalHost) && m_httpServer->bind(tcp)) {
        m_serverUrl = u"http://127.0.0.1:"_s + QString::number(tcp->serverPort()) + u'/';
        emit serverUrlChanged();
        qInfo() << "EPUB preview server:" << m_serverUrl;
    } else {
        qWarning() << "failed to start local EPUB preview server";
        delete tcp;
    }
    initServer();
#endif
}

EpubReader::~EpubReader()
{
    if (s_activeReader == this)
        s_activeReader = nullptr;
}

QByteArray EpubReader::dataForUrl(const QUrl &url)
{
    return url.scheme() == u"epub"_s ? readEntry(url.path()) : QByteArray{};
}

QVariant EpubReader::imageResource(const QUrl &url)
{
    if (url.scheme() != u"epub"_s)
        return {};
    static constexpr qsizetype budget = 64 * 1024 * 1024;
    const QString rel = cleanRelPath(url.path());
    {
        QMutexLocker locker(&m_storeMutex);
        if (auto it = m_imageCache.find(rel); it != m_imageCache.end()) {
            m_imageCacheOrder.removeAll(rel);
            m_imageCacheOrder.append(rel);
            return it.value();
        }
    }
    const QByteArray bytes = readEntry(rel);
    if (bytes.isEmpty())
        return {};
    QImage image;
    if (!image.loadFromData(bytes))
        return {};
    {
        QMutexLocker locker(&m_storeMutex);
        while (!m_imageCacheOrder.isEmpty() && m_imageCacheBytes + image.sizeInBytes() > budget) {
            const QString victim = m_imageCacheOrder.takeFirst();
            m_imageCacheBytes -= m_imageCache.value(victim).sizeInBytes();
            m_imageCache.remove(victim);
        }
        if (!m_imageCache.contains(rel)) {
            m_imageCache.insert(rel, image);
            m_imageCacheOrder.append(rel);
            m_imageCacheBytes += image.sizeInBytes();
        }
    }
    return image;
}

bool EpubReader::hasEntry(const QString &relPath) const
{
    QMutexLocker locker(&m_storeMutex);
    return m_entries.contains(cleanRelPath(relPath));
}

QByteArray EpubReader::readEntry(const QString &relPath)
{
    static constexpr qsizetype cacheBudget = 64 * 1024 * 1024;
    const QString rel = cleanRelPath(relPath);
    QMutexLocker locker(&m_storeMutex);
    if (auto it = m_entryCache.find(rel); it != m_entryCache.end()) {
        m_entryCacheOrder.removeAll(rel);
        m_entryCacheOrder.append(rel);
        return it.value();
    }
    const auto it = m_entries.constFind(rel);
    if (it == m_entries.constEnd())
        return {};
    QByteArray data = zipReadEntry(m_bookSourcePath, m_bookSourceData, it.value());
    if (data.size() > cacheBudget)
        return data; // too large to cache; serve it uncached
    while (!m_entryCacheOrder.isEmpty() && m_entryCacheBytes + data.size() > cacheBudget) {
        const QString victim = m_entryCacheOrder.takeFirst();
        m_entryCacheBytes -= m_entryCache.value(victim).size();
        m_entryCache.remove(victim);
    }
    m_entryCache.insert(rel, data);
    m_entryCacheOrder.append(rel);
    m_entryCacheBytes += data.size();
    return data;
}

void EpubReader::initServer()
{
    if (!m_httpServer)
        return;
    m_httpServer->route(u"/"_s, this, [this](const QHttpServerRequest &req) {
        return servePath(req.url());
    });
    // Catch-all for any path depth (replaces 5 hard-coded <arg> routes).
    m_httpServer->setMissingHandler(this, [this](const QHttpServerRequest &req,
                                                QHttpServerResponder &responder) {
        responder.sendResponse(servePath(req.url()));
    });
}

QHttpServerResponse EpubReader::servePath(const QUrl &url) const
{
    // Book switching reuses the same URLs for different content; never let
    // a browser serve stale pages/images from cache across books. Applied
    // here rather than in an after-request handler because responses sent
    // through the missing handler bypass those.
    auto withNoCache = [](QHttpServerResponse resp) {
        QHttpHeaders headers = resp.headers();
        headers.append("Cache-Control", "no-store");
        headers.append("Pragma", "no-cache");
        resp.setHeaders(headers);
        return resp;
    };
    QString rel = cleanRelPath(QUrl::fromPercentEncoding(url.path().toUtf8()));
    const bool rootAlias = rel.isEmpty();
    if (rootAlias) {
        if (m_spines.isEmpty())
            return withNoCache(QHttpServerResponse(QHttpServerResponse::StatusCode::NotFound));
        rel = m_spines.at(m_currentChapter < m_spines.size() ? m_currentChapter : 0);
    }
    if (rel == u"__epub_version"_s)
        return withNoCache(QHttpServerResponse(QByteArrayLiteral("text/plain"),
                                               QString::number(m_appliedBooks).toUtf8()));
    if (rel == u"__epub_open"_s) {
        const QString path = QUrlQuery(url.query(QUrl::FullyDecoded)).queryItemValue(u"path"_s);
        const QString seed = QString::number(m_appliedBooks); // before opening
        if (!path.isEmpty())
            const_cast<EpubReader *>(this)->openBook(path, 0);
        const QByteArray page = "<!DOCTYPE html><html><head><meta charset=\"utf-8\"/>"
            "<title>正在打开</title>" + pollScript(seed)
            + "</head><body><p>正在打开书籍…</p></body></html>";
        return withNoCache(QHttpServerResponse(QByteArrayLiteral("text/html; charset=utf-8"), page));
    }
    if (rel == u"__epub_rendition"_s) {
        const int idx = QUrlQuery(url.query(QUrl::FullyDecoded)).queryItemValue(u"i"_s).toInt();
        const QString seed = QString::number(m_appliedBooks); // before opening
        if (idx >= 0 && idx < m_renditions.size())
            const_cast<EpubReader *>(this)->openRendition(idx);
        const QByteArray page = "<!DOCTYPE html><html><head><meta charset=\"utf-8\"/>"
            "<title>正在打开</title>" + pollScript(seed)
            + "</head><body><p>正在切换版本…</p></body></html>";
        return withNoCache(QHttpServerResponse(QByteArrayLiteral("text/html; charset=utf-8"), page));
    }
    QMutexLocker locker(&m_storeMutex);
    if (!m_entries.contains(rel))
        return withNoCache(QHttpServerResponse(QHttpServerResponse::StatusCode::NotFound));
    locker.unlock();

    QByteArray data = const_cast<EpubReader *>(this)->readEntry(rel);
    if (data.isEmpty())
        return withNoCache(QHttpServerResponse(QHttpServerResponse::StatusCode::NotFound));
    // Browser preview: inline a minimal image constraint style (the app's
    // RichText view never used external CSS; see previewHtml()).
    const QString suffix = QFileInfo(rel).suffix().toLower();
    const bool isHtml = suffix == u"xhtml"_s || suffix == u"html"_s || suffix == u"htm"_s
        || m_htmlPaths.contains(rel) || looksLikeHtml(data);
    if (isHtml) {
        // Served at "/" the browser would resolve relative links against
        // the server root instead of the chapter's in-zip directory; a
        // <base> element restores the correct resolution.
        const QString baseDir = rootAlias ? cleanRelPath(QFileInfo(rel).path()) : QString();
        const int spineIdx = m_lookupIndex.value(rel, -1);
        const QString prevRel = spineIdx > 0 ? m_spines.at(spineIdx - 1) : QString();
        const QString nextRel = (spineIdx >= 0 && spineIdx + 1 < m_spines.size())
            ? m_spines.at(spineIdx + 1) : QString();
        // Serve as text/html: application/xhtml+xml makes several browsers
        // download the page instead of rendering it.
        return withNoCache(QHttpServerResponse(QByteArrayLiteral("text/html; charset=utf-8"),
                                               previewHtml(data, baseDir, prevRel, nextRel)));
    }
    QByteArray mime = QMimeDatabase().mimeTypeForFile(rel).name().toUtf8();
    if (mime.isEmpty() || mime == "application/octet-stream") {
        const QByteArray sniffed = sniffedMime(data);
        if (!sniffed.isEmpty())
            mime = sniffed;
    }
    return withNoCache(QHttpServerResponse(
        mime.isEmpty() ? QByteArrayLiteral("application/octet-stream") : mime, data));
}

bool EpubReader::fileExists(const QString &path) const
{
    const QString local = localPath(path);
    // content:// URIs cannot be stat'ed reliably through Qt's file engine
    // (OEM providers); let openBook()'s worker-side copy decide.
    return local.startsWith(u"content://"_s) || QFileInfo(local).isFile();
}

void EpubReader::refreshBusy()
{
    // Busy is derived from the three job kinds. The old single-flag scheme
    // (with its `bookGeneration == 0 || !busy` clear rule in the folder
    // completion path) could leave the overlay stuck forever after a
    // library-folder change with a book already open.
    const bool busy = m_parseBusy || m_sliceBusy || m_folderBusy;
    if (m_busy == busy)
        return;
    m_busy = busy;
    emit busyChanged();
}

void EpubReader::setCurrentChapter(int chapter)
{
    if (m_currentChapter == chapter)
        return;
    m_currentChapter = chapter;
    emit currentChapterChanged();
}

void EpubReader::parse_epub(const QString &fn)
{
    openBook(fn, 0);
}

void EpubReader::openBook(const QString &path, int chapter)
{
    const QString source = localPath(path);
    if (!source.startsWith(u"content://"_s) && !QFileInfo(source).isFile()) {
        emit errorOccurred(u"文件不存在: "_s + source);
        return;
    }
    startParse(source, {}, chapter);
}

void EpubReader::openRendition(int index)
{
    if (index < 0 || index >= m_renditions.size() || index == m_currentRendition)
        return;
    if (m_bookPath.isEmpty())
        return;
    startParse(m_bookPath, m_renditions.at(index).opfRel, m_currentChapter);
}

void EpubReader::startParse(const QString &source, const QString &opfRel, int chapter)
{
    const quint64 generation = ++m_bookGeneration;
    m_parseBusy = true;
    refreshBusy();

#if defined(Q_OS_WASM)
    // The picked file is a weblocalfile: Blob. Reopening it by path from a
    // QtConcurrent worker thread aborts the whole app ("Assertion failed:
    // invalid handle: NNN" in qstdweb::File / emval), and GUI-thread file
    // engines need JSPI to block. So on WebAssembly: read the book into
    // memory exactly once, here on the GUI thread, then parse it from
    // memory synchronously (no worker threads touch the Blob, QFont or
    // QTextDocument; this also drops the COOP/COEP requirement of the
    // multithreaded kit). The busy indicator cannot animate while the
    // synchronous work runs, which is the accepted trade-off.
    const QByteArray sourceData = readAllFile(source);
    if (sourceData.isEmpty()) {
        m_parseBusy = false;
        refreshBusy();
        emit errorOccurred(u"无法读取所选 EPUB 文件。WebAssembly 需要支持 JSPI 的浏览器（如最新版 Chrome/Edge）"_s);
        return;
    }
    finishParse(parseBookFiles(source, sourceData, opfRel), generation, chapter);
#else
    auto *watcher = new QFutureWatcher<ParsedBook>(this);
    connect(watcher, &QFutureWatcher<ParsedBook>::finished, this,
            [this, watcher, generation, chapter]() {
                const ParsedBook book = watcher->result();
                watcher->deleteLater();
                finishParse(book, generation, chapter);
            });
    watcher->setFuture(QtConcurrent::run([source, opfRel]() {
#if defined(Q_OS_ANDROID)
        // SAF-picked / VIEW-intent books arrive as content:// URIs. Copy
        // once into app-private storage (on this worker thread) and parse
        // the local copy, so lazy entry reads are plain file I/O instead
        // of reopening the documents provider for every entry.
        QString effective = source;
        if (source.startsWith(u"content://"_s)) {
            const QString cached = copyContentBookToCache(source);
            if (!cached.isEmpty())
                effective = cached;
        }
        return parseBookFiles(effective, {}, opfRel);
#else
        return parseBookFiles(source, {}, opfRel);
#endif
    }));
#endif
}

void EpubReader::finishParse(const ParsedBook &book, quint64 generation, int chapter)
{
    if (generation != m_bookGeneration)
        return; // superseded by a newer openBook() call
    m_parseBusy = false;
    refreshBusy();
    if (!book.ok) {
        emit errorOccurred(book.error.isEmpty() ? u"打开 EPUB 失败"_s : book.error);
        return;
    }
    applyBook(book, chapter);
}

void EpubReader::applyBook(const ParsedBook &book, int startChapter)
{
    {
        QMutexLocker locker(&m_storeMutex);
        m_bookSourcePath = book.sourcePath;
        m_bookSourceData = book.sourceData;
        m_entries = book.entries;
        m_entryCache.clear();
        m_entryCacheOrder.clear();
        m_entryCacheBytes = 0;
        m_imageCache.clear();
        m_imageCacheOrder.clear();
        m_imageCacheBytes = 0;
    }
    m_bookPath = book.sourcePath;
    m_title = book.title;
    m_tocRelDir = book.tocRelDir;
    m_spines = book.spines;
    m_htmlPaths = book.htmlPaths;
    m_renditions = book.renditions;
    m_renditionTitles.clear();
    for (const auto &info : book.renditions)
        m_renditionTitles << info.title;
    m_currentRendition = book.renditionIndex;
    m_lookupIndex.clear();
    for (int i = 0; i < m_spines.size(); ++i)
        m_lookupIndex.insert(m_spines.at(i), i);
    m_currentChapter = 0;

    m_tocModel->clear();
    m_tocModel->setHorizontalHeaderLabels({u"目录"_s});
    for (const auto &entry : book.toc)
        m_tocModel->appendRow(makeTocItem(entry));
    m_tocSidebarHtml = book.tocSidebarHtml; // built on the parse thread

    emit bookTitleChanged();
    emit bookPathChanged();
    emit chapterCountChanged();
    emit currentChapterChanged();
    emit renditionsChanged();
    emit currentRenditionChanged();
    emit fileLoaded(book.title);
    loadPageByIndex(qBound(0, startChapter, m_spines.size() - 1));
    ++m_appliedBooks; // browser previews poll this and reload to "/"
}

void EpubReader::loadFolder(const QString &dir, int depth)
{
    const QString path = localPath(dir);
    if (path.isEmpty())
        return;
    const quint64 generation = ++m_folderGeneration;
    m_folderBusy = true;
    refreshBusy();
#if defined(Q_OS_WASM)
    // No worker threads on WebAssembly (see startParse()); the MEMFS scan
    // is cheap and a weblocalfile folder path simply yields no entries.
    const LibraryEntry root = scanFolderRecursive(path, 0, qMax(0, depth));
    if (generation != m_folderGeneration)
        return;
    m_folderBusy = false;
    refreshBusy();
    applyLibrary(root.children);
    emit folderLoaded();
#else
    auto *watcher = new QFutureWatcher<LibraryEntry>(this);
    connect(watcher, &QFutureWatcher<LibraryEntry>::finished, this,
            [this, watcher, generation]() {
                const LibraryEntry root = watcher->result();
                watcher->deleteLater();
                if (generation != m_folderGeneration)
                    return;
                m_folderBusy = false;
                refreshBusy();
                applyLibrary(root.children);
                emit folderLoaded();
            });
    watcher->setFuture(QtConcurrent::run([path, depth]() {
        return scanFolderRecursive(path, 0, qMax(0, depth));
    }));
#endif
}

void EpubReader::applyLibrary(const QList<LibraryEntry> &entries)
{
    int files = 0;
    std::function<void(const QList<LibraryEntry> &, QStandardItem *)> build =
        [&build, &files](const QList<LibraryEntry> &list, QStandardItem *parent) {
            for (const auto &e : list) {
                auto *item = new QStandardItem(e.name);
                item->setData(e.path, Qt::ToolTipRole);
                if (e.isDir)
                    build(e.children, item);
                else
                    ++files;
                parent->appendRow(item);
            }
        };
    m_epubModel->clear();
    m_epubModel->setHorizontalHeaderLabels({u"书库"_s});
    build(entries, m_epubModel->invisibleRootItem());
    m_libraryPanelHtml = buildLibraryPanelHtml();
    if (files != m_libraryCount) {
        m_libraryCount = files;
        emit libraryCountChanged();
    }
}

void EpubReader::clearAll()
{
    ++m_bookGeneration;
    ++m_folderGeneration;
    ++m_sliceGeneration;
    m_parseBusy = false;
    m_sliceBusy = false;
    m_folderBusy = false;
    refreshBusy();
    m_currentChapterRel.clear();
    m_currentChapterHtml.clear();
    {
        QMutexLocker locker(&m_storeMutex);
        m_bookSourcePath.clear();
        m_bookSourceData.clear();
        m_entries.clear();
        m_entryCache.clear();
        m_entryCacheOrder.clear();
        m_entryCacheBytes = 0;
        m_imageCache.clear();
        m_imageCacheOrder.clear();
        m_imageCacheBytes = 0;
    }
    m_bookPath.clear();
    m_title.clear();
    m_tocRelDir.clear();
    m_tocSidebarHtml.clear();
    m_libraryPanelHtml.clear();
    m_currentRelDir.clear();
    m_spines.clear();
    m_htmlPaths.clear();
    m_renditions.clear();
    m_renditionTitles.clear();
    m_currentRendition = 0;
    m_lookupIndex.clear();
    m_currentChapter = 0;
    m_tocModel->clear();
    m_epubModel->clear();
    m_libraryCount = 0;
    emit libraryCountChanged();
    emit bookTitleChanged();
    emit bookPathChanged();
    emit chapterCountChanged();
    emit currentChapterChanged();
    emit renditionsChanged();
    emit currentRenditionChanged();
}

QString EpubReader::buildLibraryPanelHtml()
{
    QString html = u"<input type=\"checkbox\" id=\"og-lib-toggle\" class=\"og-lib-toggle\"/>"
                   u"<aside class=\"og-lib-panel\"><div class=\"og-lib-title\">书库</div>"_s;
    int count = 0;
    std::function<void(QStandardItem *)> walk = [&](QStandardItem *parent) {
        for (int i = 0; i < parent->rowCount(); ++i) {
            QStandardItem *item = parent->child(i);
            const QString path = item->data(Qt::ToolTipRole).toString();
            if (QFileInfo(path).suffix().compare(u"epub"_s, Qt::CaseInsensitive) == 0) {
                const QString href = u"/__epub_open?path="_s
                    + QString::fromUtf8(QUrl::toPercentEncoding(path));
                html += u"<a href=\"" + href.toHtmlEscaped() + u"\">"
                    + item->text().toHtmlEscaped() + u"</a>"_s;
                ++count;
            } else {
                walk(item); // folder node
            }
        }
    };
    if (QStandardItem *root = m_epubModel->invisibleRootItem())
        walk(root);
    if (count == 0)
        html += u"<p>尚未加载书库，请先在应用内打开文件夹</p>"_s;
    html += u"</aside>"_s;
    return html;
}

QByteArray EpubReader::previewHtml(const QByteArray &input, const QString &baseDirRel,
                                   const QString &prevRel, const QString &nextRel) const
{
    QByteArray data = input;
    if (data.isEmpty())
        return data;

    // Drop an leading XML declaration/BOM: the preview is served as
    // text/html, where <?xml ...?> would turn into a bogus comment.
    {
        int start = data.startsWith("\xEF\xBB\xBF") ? 3 : 0;
        while (start < data.size() && (data.at(start) == ' ' || data.at(start) == '\n' || data.at(start) == '\r' || data.at(start) == '\t'))
            ++start;
        if (data.mid(start, 5) == "<?xml") {
            const int end = data.indexOf("?>", start);
            if (end >= 0)
                data.remove(0, end + 2);
        }
    }

    // Replaces the former external injected_style.css: inlining keeps the
    // browser preview self-contained and lets the book's own stylesheets
    // govern everything except intrinsic image overflow.
    QByteArray style =
        "<style>img{max-width:100%;height:auto}"
        // Preview always lays out horizontally like the in-app RichText view;
        // some books ship -epub-writing-mode: vertical-rl which supporting
        // browsers (e.g. Firefox) would otherwise honor.
        "html{-epub-writing-mode:horizontal-tb !important;writing-mode:horizontal-tb !important}"
        ".og-toc-sidebar{position:fixed;top:0;left:0;bottom:0;width:260px;max-width:80vw;overflow:auto;"
        "background:#f5f5f5;border-right:1px solid #ccc;padding:12px;transform:translateX(-280px);"
        "transition:transform .25s;z-index:9999;font-size:14px;line-height:1.6}"
        ".og-toc-sidebar ul{list-style:none;margin:0;padding-left:16px}"
        ".og-toc-sidebar ul:first-child{padding-left:0}"
        ".og-toc-sidebar a{color:#333;text-decoration:none}"
        ".og-toc-sidebar a:hover{text-decoration:underline}"
        ".og-toc-button{position:fixed;top:8px;left:8px;z-index:10000;background:#333;color:#fff;"
        "padding:6px 10px;border-radius:4px;cursor:pointer;font-size:14px}"
        ".og-toc-toggle{display:none}"
        ".og-toc-toggle:checked ~ .og-toc-sidebar{transform:none}"
        ".og-renditions{margin-bottom:10px;padding-bottom:8px;border-bottom:1px solid #ccc}"
        ".og-renditions a{margin-right:8px}"
        ".og-toolbar{position:fixed;left:50%;transform:translateX(-50%);bottom:12px;z-index:10001;"
        "display:flex;gap:6px;background:rgba(51,51,51,.92);padding:8px;border-radius:24px}"
        ".og-btn{color:#fff;text-decoration:none;padding:8px 14px;border-radius:16px;font-size:14px;"
        "cursor:pointer;background:transparent;border:0;font-family:inherit}"
        ".og-btn:hover{background:#555}"
        ".og-btn-disabled{opacity:.35;pointer-events:none}"
        ".og-lib-panel{position:fixed;top:0;right:0;bottom:0;width:300px;max-width:85vw;overflow:auto;"
        "background:#f5f5f5;border-left:1px solid #ccc;padding:12px;transform:translateX(320px);"
        "transition:transform .25s;z-index:9999;font-size:14px}"
        ".og-lib-panel a{display:block;padding:9px 6px;color:#333;text-decoration:none;border-bottom:1px solid #e3e3e3}"
        ".og-lib-panel a:hover{background:#eee}"
        ".og-lib-title{font-weight:bold;margin-bottom:8px}"
        ".og-lib-toggle{display:none}"
        ".og-lib-toggle:checked ~ .og-lib-panel{transform:none}"
        ".og-rend-panel{position:fixed;left:50%;transform:translateX(-50%);bottom:64px;z-index:10001;"
        "background:#fff;border:1px solid #ccc;border-radius:8px;padding:10px 14px;display:none;"
        "box-shadow:0 2px 12px rgba(0,0,0,.2);min-width:220px;font-size:14px}"
        ".og-rend-toggle{display:none}"
        ".og-rend-toggle:checked ~ .og-rend-panel{display:block}"
        ".og-rend-panel a{display:block;padding:7px 8px;color:#333;text-decoration:none}"
        ".og-rend-panel a:hover{background:#eee}"
        ".og-rend-current{padding:7px 8px;font-weight:bold}"
        ".og-font-panel{position:fixed;right:12px;bottom:64px;z-index:10001;background:#fff;"
        "border:1px solid #ccc;border-radius:8px;padding:10px 12px;display:none;box-shadow:0 2px 12px rgba(0,0,0,.2)}"
        "html.og-font-open .og-font-panel{display:block}"
        ".og-font-panel button{padding:6px 10px;margin:0 2px;cursor:pointer}"
        ".og-font-value{display:inline-block;min-width:44px;text-align:center}"
        "</style>";
    if (!baseDirRel.isEmpty()) {
        // XHTML is XML: <base> must be self-closing or browsers reject the page.
        // Percent-encode per path segment so '/' separators stay intact.
        QStringList segments = baseDirRel.split(u'/');
        for (QString &seg : segments)
            seg = QString::fromUtf8(QUrl::toPercentEncoding(seg));
        style = "<base href=\"/" + segments.join(u'/').toUtf8() + "/\"/>" + style;
    }
    // Auto-refresh: when a different book is applied in the app, reload at
    // the root URL (which always serves the new book's current chapter).
    // The script deliberately contains no '<' or '&' so it stays valid
    // inside XHTML without CDATA.
    style += pollScript(QString::number(m_appliedBooks)) + fontScript();

    // Cheap string injection instead of a full DOM parse+serialize per page
    // (the old DOM round-trip also mangled namespaces/SVG/doctypes).
    bool inserted = false;
    static const QList<QByteArray> beforeHead = {"</head>", "</HEAD>", "</Head>"};
    for (const QByteArray &needle : beforeHead) {
        const int pos = data.indexOf(needle);
        if (pos >= 0) {
            data.insert(pos, style);
            inserted = true;
            break;
        }
    }
    if (!inserted) {
        static const QList<QByteArray> afterHead = {"<head>", "<HEAD>", "<head ", "<HEAD "};
        for (const QByteArray &needle : afterHead) {
            const int pos = data.indexOf(needle);
            if (pos >= 0) {
                const int gt = data.indexOf('>', pos);
                if (gt >= 0) {
                    data.insert(gt + 1, style);
                    inserted = true;
                    break;
                }
            }
        }
    }
    if (!inserted) {
        const int bodyPos = data.indexOf("<body");
        if (bodyPos >= 0)
            data.insert(bodyPos, style);
        else
            data.prepend(style);
    }

    // TOC sidebar + library panel + bottom toolbar as first body content
    // (checkbox/label/aside siblings drive the CSS-only toggles). Absolute
    // links work from any served page.
    {
        auto navLink = [](const QString &rel, const QString &label) {
            return rel.isEmpty()
                ? u"<span class=\"og-btn og-btn-disabled\">"_s + label + u"</span>"_s
                : u"<a class=\"og-btn\" href=\"/"_s + encodeUrlPath(rel) + u"\">"_s + label + u"</a>"_s;
        };
        QString rendPanel;
        if (m_renditions.size() > 1) {
            rendPanel = u"<input type=\"checkbox\" id=\"og-rend-toggle\" class=\"og-rend-toggle\"/>"
                        u"<aside class=\"og-rend-panel\">"_s;
            for (int i = 0; i < m_renditions.size(); ++i) {
                const QString title = m_renditionTitles.at(i).toHtmlEscaped();
                rendPanel += (i == m_currentRendition)
                    ? u"<div class=\"og-rend-current\">✓ "_s + title + u"</div>"_s
                    : u"<a href=\"/__epub_rendition?i="_s + QString::number(i) + u"\">"_s + title + u"</a>"_s;
            }
            rendPanel += u"</aside>"_s;
        }
        const QString rendButton = m_renditions.size() > 1
            ? u"<label class=\"og-btn\" for=\"og-rend-toggle\">版本</label>"_s : QString();
        const QString bodyPayload = m_tocSidebarHtml + m_libraryPanelHtml + rendPanel
            + u"<div class=\"og-toolbar\">"_s
            + navLink(prevRel, u"‹ 上一章"_s)
            + u"<label class=\"og-btn\" for=\"og-lib-toggle\">书库</label>"_s
            + rendButton
            + u"<button type=\"button\" class=\"og-btn\" id=\"og-font-button\">字体</button>"_s
            + navLink(nextRel, u"下一章 ›"_s)
            + u"</div>"_s
            + u"<div class=\"og-font-panel\" id=\"og-font-panel\">"
              u"<button type=\"button\" class=\"og-font-dec\">A−</button>"
              u"<span class=\"og-font-value\">100%</span>"
              u"<button type=\"button\" class=\"og-font-inc\">A+</button>"
              u"<button type=\"button\" class=\"og-font-reset\">重置</button></div>"_s;
        const int bodyPos = data.indexOf("<body");
        if (bodyPos >= 0) {
            const int gt = data.indexOf('>', bodyPos);
            if (gt >= 0)
                data.insert(gt + 1, bodyPayload.toUtf8());
        }
    }
    return data;
}

void EpubReader::loadPage(const QString &relPath)
{
    if (m_spines.isEmpty() || m_bookSourcePath.isEmpty())
        return;
    const QString rel = cleanRelPath(relPath);
    if (!hasEntry(rel)) {
        emit errorOccurred(u"章节文件不存在: "_s + rel);
        return;
    }
    const QString dir = cleanRelPath(QFileInfo(rel).path());
    m_currentRelDir = dir;
    if (const auto it = m_lookupIndex.constFind(rel); it != m_lookupIndex.constEnd())
        setCurrentChapter(it.value());

    // epub:// base lets QTextDocument resolve relative <img> via our
    // resource provider instead of the filesystem.
    m_baseUrl = u"epub:///"_s + (dir.isEmpty() ? QString() : dir + u'/');
    emit baseUrlChanged();

    m_currentChapterRel = rel;
    m_currentChapterHtml = readEntry(rel);
    const QString html = decodeChapterText(m_currentChapterHtml);
    emit pageLoaded(html, m_baseUrl, rel);
    if (m_pageW > 0 && m_pageH > 0 && m_fontPx > 0) {
        startSlicing();
    } else {
        // Viewport metrics not known yet (QML still laying out): deliver the
        // chapter unsliced; setViewportMetrics() will re-slice once it arrives.
        m_sliceBusy = false;
        refreshBusy();
        emit pagesReady({html}, {}, rel);
    }
}

void EpubReader::setViewportMetrics(int widthPx, int heightPx, int fontPx)
{
    widthPx = qMax(0, widthPx);
    heightPx = qMax(0, heightPx);
    fontPx = qMax(0, fontPx);
    if (widthPx == m_pageW && heightPx == m_pageH && fontPx == m_fontPx)
        return;
    m_pageW = widthPx;
    m_pageH = heightPx;
    m_fontPx = fontPx;
    if (!m_currentChapterHtml.isEmpty() && widthPx > 0 && heightPx > 0 && fontPx > 0)
        startSlicing();
}

void EpubReader::startSlicing()
{
    if (m_currentChapterHtml.isEmpty() || m_pageW <= 0 || m_pageH <= 0 || m_fontPx <= 0)
        return;
    const quint64 generation = ++m_sliceGeneration;
    m_sliceBusy = true;
    refreshBusy();

    const QByteArray html = m_currentChapterHtml;
    SliceContext ctx;
    ctx.sourcePath = m_bookSourcePath;
    ctx.sourceData = m_bookSourceData;
    ctx.entries = m_entries;
    ctx.baseUrl = QUrl(m_baseUrl);
    ctx.chapterDirRel = cleanRelPath(QFileInfo(m_currentChapterRel).path());
    ctx.pageW = m_pageW;
    ctx.pageH = m_pageH;
    ctx.cache = std::make_shared<SliceEntryCache>();
    const QString rel = m_currentChapterRel;
    const int fontPx = m_fontPx;
    const QFont baseFont = QGuiApplication::font();

#if defined(Q_OS_WASM)
    // No worker threads on WebAssembly (see startParse()): QTextDocument /
    // QFont measurement stays on the GUI thread, reading images from the
    // in-memory book bytes.
    SliceContext sliceCtx = ctx;
    sliceCtx.font = baseFont;
    sliceCtx.font.setPixelSize(fontPx);
    finishSlicing(sliceChapterPages(html, sliceCtx), generation, rel);
#else
    auto *watcher = new QFutureWatcher<SliceResult>(this);
    connect(watcher, &QFutureWatcher<SliceResult>::finished, this,
            [this, watcher, generation, rel]() {
                const SliceResult result = watcher->result();
                watcher->deleteLater();
                finishSlicing(result, generation, rel);
            });
    watcher->setFuture(QtConcurrent::run([html, ctx, fontPx, baseFont]() {
        SliceContext sliceCtx = ctx;
        sliceCtx.font = baseFont;
        sliceCtx.font.setPixelSize(fontPx);
        return sliceChapterPages(html, sliceCtx);
    }));
#endif
}

void EpubReader::finishSlicing(const SliceResult &result, quint64 generation, const QString &rel)
{
    if (generation != m_sliceGeneration)
        return; // superseded by a newer chapter/metrics change
    m_sliceBusy = false;
    refreshBusy();
    QVariantMap anchors;
    for (auto it = result.anchors.constBegin(); it != result.anchors.constEnd(); ++it)
        anchors.insert(it.key(), it.value());
    emit pagesReady(result.pages, anchors, rel);
}

void EpubReader::loadPageByIndex(int index)
{
    if (index < 0 || index >= m_spines.size())
        return;
    loadPage(m_spines.at(index));
}

void EpubReader::loadPageByToc(const QString &link)
{
    loadPageByLink(link);
}

void EpubReader::loadPageByLink(const QString &link)
{
    const QString input = link.trimmed();
    if (input.isEmpty() || m_bookSourcePath.isEmpty())
        return;

    const QUrl url(input);
    QString path;
    if (url.scheme() == u"epub"_s || url.scheme() == u"file"_s
        || url.scheme() == u"http"_s || url.scheme() == u"https"_s)
        path = QUrl::fromPercentEncoding(url.path().toUtf8());
    else
        path = QUrl::fromPercentEncoding(splitFragment(input).first.toUtf8());

    path = QDir::cleanPath(path);
    if (cleanRelPath(path).isEmpty()) {
        // Fragment-only link ("#id"): reload the current chapter so the
        // caller's pending anchor is consumed by pagesReady().
        if (!m_currentChapterRel.isEmpty())
            loadPage(m_currentChapterRel);
        return;
    }
    QStringList candidates;
    candidates << cleanRelPath(path);
    if (!QFileInfo(path).isAbsolute()) {
        if (!m_tocRelDir.isEmpty())
            candidates << cleanRelPath(m_tocRelDir + u'/' + path);
        if (!m_currentRelDir.isEmpty())
            candidates << cleanRelPath(m_currentRelDir + u'/' + path);
    }
    for (const QString &candidate : candidates) {
        if (candidate.isEmpty())
            continue;
        if (m_lookupIndex.contains(candidate) || hasEntry(candidate)) {
            loadPage(candidate);
            return;
        }
    }
}

void EpubReader::forward()
{
    if (m_currentChapter + 1 < m_spines.size())
        loadPageByIndex(m_currentChapter + 1);
}

void EpubReader::backward()
{
    if (m_currentChapter > 0)
        loadPageByIndex(m_currentChapter - 1);
}

void EpubReader::aboutInfo()
{
    emit about(QString::fromUtf8(readAllFile(u":/CHANGES.md"_s)));
}
