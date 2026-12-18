#pragma once

#include <QJsonObject>
#include <QString>

namespace Facts {

QString native(const QJsonObject &item);
QString cloud(const QJsonObject &details);
QString sources(const QJsonObject &details);

} // namespace Facts
