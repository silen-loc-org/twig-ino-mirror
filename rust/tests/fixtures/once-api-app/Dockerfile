FROM busybox:1.36

RUN mkdir -p /www && printf 'ready\n' > /www/up

CMD ["httpd", "-f", "-v", "-p", "80", "-h", "/www"]
