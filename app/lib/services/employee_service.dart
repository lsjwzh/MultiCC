import 'dart:convert';

import 'package:http/http.dart' as http;

import 'settings_service.dart';

/// Uses the target machine's authenticated employee API, including scoped URLs.
class EmployeeService {
  EmployeeService({required this.settings, this.httpClient});

  final SettingsService settings;
  final http.Client? httpClient;

  Future<Map<String, dynamic>> request(
    String path, {
    String method = 'GET',
    Map<String, dynamic>? body,
  }) async {
    final client = httpClient ?? http.Client();
    try {
      final request = http.Request(method, Uri.parse(settings.buildHttpUrl('/api/employees$path')));
      request.headers['Content-Type'] = 'application/json';
      if (settings.token.isNotEmpty) request.headers['X-Access-Token'] = settings.token;
      if (body != null) request.body = jsonEncode(body);
      final response = await http.Response.fromStream(
        await client.send(request).timeout(const Duration(seconds: 15)),
      ).timeout(const Duration(seconds: 15));
      final decoded = jsonDecode(response.body);
      if (response.statusCode >= 400 || decoded is! Map || decoded['ok'] == false) {
        throw Exception(decoded is Map ? decoded['error'] ?? 'HTTP ${response.statusCode}' : 'HTTP ${response.statusCode}');
      }
      return Map<String, dynamic>.from(decoded);
    } finally {
      if (httpClient == null) client.close();
    }
  }

  Future<List<Map<String, dynamic>>> list({bool includeArchived = false}) async {
    final value = await request(includeArchived ? '?includeArchived=1' : '');
    return (value['employees'] as List? ?? const []).whereType<Map>()
        .map((e) => Map<String, dynamic>.from(e)).toList();
  }

  String path(String id) => '/${Uri.encodeComponent(id)}';
}
