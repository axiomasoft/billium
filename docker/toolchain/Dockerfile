FROM postgres:19.0-trixie AS postgres_client
FROM python:3.15.2-slim-trixie AS python

FROM php:8.6.0-cli-trixie

ARG DART_VERSION=3.14.1
ARG COMPOSER_VERSION=2.11.3

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        git unzip ca-certificates curl \
        libbz2-1.0 libdb5.3t64 libexpat1 libffi8 libgdbm6t64 liblzma5 libmpdec4 \
        libncursesw6 libreadline8t64 libsqlite3-0 libuuid1 libzstd1 \
        libicu-dev libgmp-dev libonig-dev libzip-dev libpq-dev \
    && docker-php-ext-install -j"$(nproc)" bcmath intl gmp mbstring pcntl zip pdo_pgsql \
    && rm -rf /var/lib/apt/lists/*

RUN curl -fsSL --retry 3 -o /usr/local/bin/composer \
        "https://getcomposer.org/download/${COMPOSER_VERSION}/composer.phar" \
    && echo "04f8b003da4e3a2459056591fbfebd02b4dc3e5adeb158616b90cf55a65113ec  /usr/local/bin/composer" | sha256sum -c - \
    && chmod 0755 /usr/local/bin/composer

# Copy CPython from the same Debian release as the PHP image.
COPY --from=python /usr/local/ /usr/local/
RUN ldconfig && python3 --version

RUN curl -fsSL --retry 3 -o /tmp/dart.zip \
        "https://storage.googleapis.com/dart-archive/channels/stable/release/${DART_VERSION}/sdk/dartsdk-linux-x64-release.zip" \
    && unzip -q /tmp/dart.zip -d /opt \
    && chmod -R a+rX /opt/dart-sdk \
    && rm /tmp/dart.zip

COPY requirements.txt /tmp/requirements.txt
RUN python3 -m venv /opt/tooling \
    && /opt/tooling/bin/pip install --no-cache-dir -r /tmp/requirements.txt

RUN mkdir -p /tmp/home /tmp/composer /tmp/pub-cache \
    && chmod 1777 /tmp/home /tmp/composer /tmp/pub-cache

ENV PATH=/opt/tooling/bin:/opt/dart-sdk/bin:$PATH

COPY --from=postgres_client /usr/lib/postgresql/19/bin/pg_dump /usr/lib/postgresql/19/bin/pg_restore /usr/lib/postgresql/19/bin/psql /usr/local/bin/
COPY --from=postgres_client /usr/lib/*-linux-gnu/libpq.so.5 /usr/local/lib/
RUN ldconfig && pg_dump --version && pg_restore --version && psql --version

WORKDIR /workspace
