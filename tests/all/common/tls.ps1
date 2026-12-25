# Gives a server without encryption one with it, on this computer only: a relay with
# certificates made for the test. It ends, and takes its keys with it, when its input does.
param([string] $Folder, [int] $Port)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.IO;
using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Threading;

public static class Relay {
    static X509Certificate2 Make(RSA key, string host, int from, int until) {
        var name = "CN=" + host + ", O=Ultra SVN test";
        var request = new CertificateRequest(name, key, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
        var names = new SubjectAlternativeNameBuilder();
        names.AddDnsName(host);
        request.CertificateExtensions.Add(names.Build());
        var now = DateTimeOffset.UtcNow;
        using (var made = request.CreateSelfSigned(now.AddDays(from), now.AddDays(until)))
            return new X509Certificate2(made.Export(X509ContentType.Pfx, ""), "");
    }

    static void Pass(Stream from, Stream to) {
        try { from.CopyTo(to, 4096); } catch (Exception) { }
        try { from.Close(); } catch (Exception) { }
        try { to.Close(); } catch (Exception) { }
    }

    static void Serve(TcpClient client, X509Certificate2 certificate, int port) {
        try {
            var secure = new SslStream(client.GetStream());
            secure.AuthenticateAsServer(certificate, false, SslProtocols.Tls12, false);
            var plain = new TcpClient("127.0.0.1", port).GetStream();
            new Thread(() => Pass(secure, plain)) { IsBackground = true }.Start();
            Pass(plain, secure);
        } catch (Exception) { client.Close(); }
    }

    public static void Run(string folder, int port) {
        var made = new Dictionary<string, X509Certificate2>();
        using (var key = new RSACng(2048)) {
            made["first"] = Make(key, "localhost", -1, 30);
            made["second"] = Make(key, "localhost", -1, 40);
            made["expired"] = Make(key, "localhost", -30, -1);
            made["future"] = Make(key, "localhost", 1, 30);
            made["host"] = Make(key, "other.example", -1, 30);
        }
        var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        new Thread(() => {
            while (true) {
                var client = listener.AcceptTcpClient();
                var name = File.ReadAllText(Path.Combine(folder, "certificate"));
                new Thread(() => Serve(client, made[name], port)) { IsBackground = true }.Start();
            }
        }) { IsBackground = true }.Start();
        Console.Out.WriteLine(((IPEndPoint)listener.LocalEndpoint).Port);
        Console.Out.Flush();
        while (Console.In.Read() >= 0) { }
        foreach (var certificate in made.Values) certificate.Reset();
    }
}
"@
[Relay]::Run($Folder, $Port)