FROM python:3.11-slim-bookworm

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1

RUN pip install --no-cache-dir "Pillow==12.1.1"

WORKDIR /app
COPY bridge.py /app/bridge.py

EXPOSE 8787
CMD ["python", "/app/bridge.py"]
