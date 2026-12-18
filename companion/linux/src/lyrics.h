#pragma once

#include <QJsonObject>
#include <QVariantMap>

namespace Lyrics {

// Turns native Roon lyrics {text?, lrc?, author?, publisher?} into what the
// web viewer shows:
//   {text, lines: [{ms, text}], author, publisher}
// `text` is plain, readable lyrics with line breaks and no LRC markup.
// `lines` holds timed lines sorted by time, and is empty when the lyrics carry
// no usable timestamps. Returns {} when there are no lyrics at all.
QVariantMap display(const QJsonObject &lyrics);

} // namespace Lyrics
