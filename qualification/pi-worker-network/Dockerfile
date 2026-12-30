FROM python:3.13-alpine3.21
RUN apk add --no-cache iproute2
COPY probe.py /opt/rf-network-qualification/probe.py
ENTRYPOINT ["python3", "/opt/rf-network-qualification/probe.py"]
