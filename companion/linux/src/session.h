#pragma once
#include <QNetworkRequest>
#include <QUrl>

// The bridge consumes its bootstrap secret once. Only the resulting session
// cookie and anti-forgery token are used for subsequent selected-origin calls.
inline void applySession(QNetworkRequest &request, const QByteArray &session) {
    request.setAttribute(QNetworkRequest::CookieLoadControlAttribute, QNetworkRequest::Manual);
    request.setAttribute(QNetworkRequest::CookieSaveControlAttribute, QNetworkRequest::Manual);
    const auto parts = session.split(':');
    if (parts.size() != 2 || !parts.first().startsWith("uhc_controller="))
        return;
    request.setRawHeader("Cookie", parts.first());
    request.setRawHeader("X-UHC-CSRF-Token", parts.last());
    request.setRawHeader(
        "Origin",
        request.url().adjusted(QUrl::RemovePath | QUrl::RemoveQuery | QUrl::RemoveFragment).toEncoded());
}
